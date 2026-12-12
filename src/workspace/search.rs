//! File-local search requests and navigation. Matching never runs on the editing thread.
mod matching;
pub(super) mod substitute;
pub(super) use matching::SearchCase;
pub(super) mod pcre;
use matching::{Hits, Query};
pub(crate) use matching::{SearchMode, exact_literal, exact_pattern};

use super::{
    Document, DocumentView, Effect, Mode, Workspace,
    modal_target::{EditSession, Editor, ModalTarget},
};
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
    task: SearchTask,
    canceled: Arc<AtomicBool>,
}

enum SearchTask {
    Find(Query),
    Substitute(substitute::Scan),
}

pub struct SearchResponse {
    token: Arc<AtomicBool>,
    result: SearchResult,
}

enum SearchResult {
    Find(Result<Hits, String>),
    Substitute(Result<substitute::Plan, String>),
}

impl SearchResponse {
    fn hits(self) -> Result<Hits, String> {
        match self.result {
            SearchResult::Find(result) => result,
            SearchResult::Substitute(_) => unreachable!("substitutions have their own reply token"),
        }
    }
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

    fn scan(&mut self, request: &SearchRequest) -> SearchResult {
        let pattern = match &request.task {
            SearchTask::Substitute(scan) => {
                return SearchResult::Substitute(scan.run(&request.snapshot, &request.canceled));
            }
            SearchTask::Find(pattern) => pattern,
        };
        if request.canceled() {
            return SearchResult::Find(Err("Search canceled".into()));
        }
        let (snapshot, text) = self
            .snapshot
            .get_or_insert_with(|| (Arc::clone(&request.snapshot), request.snapshot.to_string()));
        if !Arc::ptr_eq(snapshot, &request.snapshot) {
            *snapshot = Arc::clone(&request.snapshot);
            *text = request.snapshot.to_string();
        }
        SearchResult::Find(pattern.scan(text, &request.canceled))
    }
}

#[derive(Clone, Copy)]
enum SearchAnchor {
    Caret,
    Submitted,
    Repeat,
    Word(usize),
    Selection(usize),
}

impl SearchAnchor {
    fn offset(self) -> Option<usize> {
        match self {
            Self::Caret | Self::Submitted | Self::Repeat => None,
            Self::Word(offset) | Self::Selection(offset) => Some(offset),
        }
    }
}

#[derive(Clone)]
pub(super) struct RecordedSearch {
    pattern: Query,
    backward: bool,
    count: usize,
    reuse: bool,
}

impl RecordedSearch {
    pub(super) fn bytes(&self) -> usize {
        self.pattern.text.len()
    }
}

struct Pending {
    macro_frames: Vec<super::macros::Frame>,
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
    suspended: bool,
    submitted: bool,
    reuse: bool,
    rescan: Option<Query>,
    feedback: Option<String>,
    substitution: Option<substitute::Draft>,
}

struct Matches {
    revision: u64,
    hits: Hits,
    // A match may land inside a grapheme or on a line break. Remember its index
    // so repeat advances even when several hits map to the same legal cursor.
    last_hit: Option<(usize, usize)>,
}

// Share the last deliberate query, never revision-specific hit positions.
#[derive(Default)]
pub(super) struct AcceptedSearch {
    query: Option<(Query, bool)>,
    document: Option<super::DocumentId>,
}

#[derive(Default)]
pub(super) struct Search {
    pending: Option<Pending>,
    direct_interrupted_by_reload: bool,
    query: Option<(Query, bool)>,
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
    fn direct_feedback(&self) -> Option<&'static str> {
        if self.direct_interrupted_by_reload {
            Some("Esc: file reloaded")
        } else if self.pending.is_some() && self.preview.is_none() {
            Some("Esc: cancel search")
        } else {
            None
        }
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
        self.direct_interrupted_by_reload = false;
    }

    pub(super) fn suspend_macro(&mut self, frames: Vec<super::macros::Frame>) {
        self.pending
            .as_mut()
            .expect("active macro search")
            .macro_frames = frames;
    }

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
            match response.hits() {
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
    pub(super) fn small_exact(&self) -> bool {
        self.snapshot.byte_len() <= 4 * 1024 * 1024
            && matches!(&self.task, SearchTask::Find(query) if query.mode == SearchMode::Exact)
    }

    pub fn canceled(&self) -> bool {
        self.canceled.load(Ordering::Relaxed)
    }

    fn new(snapshot: &mut Option<(u64, Arc<Rope>)>, doc: &Document, pattern: Query) -> Self {
        Self::for_task(snapshot, doc, SearchTask::Find(pattern))
    }

    fn for_task(snapshot: &mut Option<(u64, Arc<Rope>)>, doc: &Document, task: SearchTask) -> Self {
        let revision = doc.revision();
        let snapshot = snapshot.get_or_insert_with(|| (revision, Arc::new(doc.snapshot())));
        if snapshot.0 != revision {
            *snapshot = (revision, Arc::new(doc.snapshot()));
        }
        Self {
            snapshot: Arc::clone(&snapshot.1),
            task,
            canceled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Workspace {
    pub(super) fn shares_document_search(&self) -> bool {
        let id = self.active_document_id();
        !self.is_terminal_buffer(id) && !self.is_explorer(id)
    }

    fn repeat_query(&self) -> Option<(Query, bool)> {
        if self.shares_document_search() {
            self.accepted_search.query.clone()
        } else {
            self.view.search.query.clone()
        }
    }

    fn land_on_search_hit(&mut self, offset: usize, anchor: SearchAnchor) {
        self.editor().land_on_search_hit(offset, anchor);
    }

    fn with_search_editor<T>(&mut self, f: impl FnOnce(&mut Editor<'_>) -> T) -> T {
        let origin = self.current_location();
        let (result, jumped) = {
            let mut editor = self.editor();
            let result = f(&mut editor);
            (result, editor.search_jump.is_some())
        };
        if jumped {
            self.record_jump(origin);
        }
        result
    }

    pub fn cancel_search(&mut self) {
        self.view.search.cancel();
    }

    pub(super) fn begin_search_preview(&mut self, backward: bool, count: usize) {
        self.editor().begin_search_preview(backward, count);
    }

    pub(super) fn dismiss_search_preview(&mut self) {
        self.editor().dismiss_search_preview();
    }

    pub(super) fn report_search_error(&mut self, error: String) {
        self.editor().report_search_error(error);
    }

    pub(super) fn update_search_preview(
        &mut self,
        mode: SearchMode,
        text: String,
    ) -> Option<Effect> {
        let query = self.draft_query(mode, text);
        self.editor().update_preview(query)
    }

    pub(super) fn submit_search_preview(
        &mut self,
        mode: SearchMode,
        text: String,
    ) -> Option<Effect> {
        let query = self.draft_query(mode, text);
        match self.editor().submit_preview(query) {
            PreviewSubmission::Inactive => None,
            PreviewSubmission::Scan(request) => Some(Effect::Search(request)),
            PreviewSubmission::Ready(pattern, matches) => {
                self.accept_search_preview(pattern, matches);
                None
            }
        }
    }

    fn finish_search_preview(&mut self, pending: Pending, result: Result<Hits, String>) {
        if pending.revision != self.document.revision() {
            self.reset_search_preview_after_reload();
            return;
        }
        if let Some((pattern, matches)) = self.editor().finish_preview(pending, result) {
            self.accept_search_preview(pattern, matches);
        }
    }
    pub(super) fn replay_search(&mut self, search: RecordedSearch) -> Option<Effect> {
        self.with_search_editor(|edit| edit.replay_search(search))
    }

    pub(super) fn execute_search(&mut self, command: crate::editing::Command) -> Option<Effect> {
        self.with_search_editor(|edit| edit.execute_search(command))
    }

    fn accept_search_preview(&mut self, pattern: Query, matches: Matches) {
        self.editor().restore_preview_origin();
        let preview = self.view.search.preview.take().expect("open search prompt");
        if !preview.reuse {
            self.remember_search(pattern.mode, pattern.text.to_string());
        }
        self.close_search_prompt();
        self.message.clear();
        if self.recording_macro().is_some() {
            self.capture_macro_search(RecordedSearch {
                pattern: pattern.clone(),
                backward: preview.backward,
                count: preview.count,
                reuse: preview.reuse,
            });
        }
        self.track_coverage_jump(|workspace| {
            workspace.with_search_editor(|edit| {
                edit.accept_preview(
                    pattern,
                    matches,
                    preview.backward,
                    preview.count,
                    preview.reuse,
                )
            })
        });
    }
    fn finish_search_for_target(&mut self, response: SearchResponse) -> bool {
        use super::InputOwner;
        let owner = self.input_owner();
        let Some(pending) = self
            .view
            .search
            .pending
            .take_if(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
        else {
            return self.finish_local_search(owner, response);
        };
        if let Some(preview) = &mut self.view.search.preview {
            if owner == InputOwner::Prompt {
                self.finish_search_preview(pending, response.hits());
                return true;
            }
            // Do not move the preview caret while Keymaps (or another
            // overlay) owns input. Enter can rescan the restored draft.
            preview.submitted = false;
            return false;
        }
        if owner != InputOwner::DirectSearch {
            return false;
        }
        self.with_search_editor(|edit| edit.finish_direct(pending, response.hits()));
        true
    }
    fn draft_query(&self, mode: SearchMode, text: String) -> Query {
        let mut query = Query::typed(mode, text);
        query.case = self.search_case();
        query
    }

    pub(super) fn reset_search_preview_after_reload(&mut self) {
        if self.invalidate_substitution_after_reload() {
            return;
        }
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
                    .map(|(mode, text)| self.draft_query(mode, text))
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
        self.view.search.direct_feedback()
    }

    pub(crate) fn search_submission_pending(&self) -> bool {
        self.view
            .search
            .preview
            .as_ref()
            .is_some_and(|preview| preview.submitted)
    }

    pub(crate) fn search_prompt_feedback(&self) -> Option<&str> {
        if let Some(target) = self.diff_text() {
            return target.search_prompt_feedback();
        }
        let preview = self.view.search.preview.as_ref()?;
        if preview.submitted {
            Some("Esc: cancel search")
        } else {
            preview.feedback.as_deref()
        }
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
                return (self.editor().scan_preview(pattern), None);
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

    /// A replay can reach another search before returning control to the frontend.
    pub fn finish_search(&mut self, response: SearchResponse) -> Option<SearchRequest> {
        let response = match response.result {
            SearchResult::Substitute(result) => {
                self.finish_substitution(&response.token, result);
                return None;
            }
            SearchResult::Find(_) => response,
        };
        if let Some(response) = self
            .view
            .search
            .finish_refresh(self.document.revision(), response)
            && let Some(response) = self.panes.finish_search_refresh(&self.document, response)
        {
            let frames = self
                .view
                .search
                .pending
                .as_mut()
                .filter(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
                .map(|pending| std::mem::take(&mut pending.macro_frames))
                .unwrap_or_default();
            if !frames.is_empty() {
                self.message.clear();
            }
            let matched = self.finish_search_for_target(response);
            if matched && !frames.is_empty() && self.message.is_empty() {
                return self.resume_macro(frames);
            }
        }
        None
    }
}

fn restore_preview_origin(document: &Document, view: &mut DocumentView) {
    if let Some(preview) = &view.search.preview {
        view.cursor = preview.cursor;
        view.top_line = preview.top_line;
        view.wrap_top = preview.wrap_top;
        view.left_column = preview.left_column;
        view.desired_column = preview.desired_column;
        if preview.revision != document.revision() {
            view.normalize_positions(document, false);
        }
    }
}

enum PreviewSubmission {
    Inactive,
    Scan(SearchRequest),
    Ready(Query, Matches),
}

impl Editor<'_> {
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
            suspended: false,
            submitted: false,
            reuse: false,
            rescan: None,
            feedback: None,
            substitution: None,
        });
    }
    fn update_preview(&mut self, pattern: Query) -> Option<Effect> {
        self.view.search.preview.as_mut()?.feedback = None;
        if pattern.text.is_empty() || self.document.len() > MAX_DOCUMENT_BYTES {
            self.cancel_search();
            self.view.search.preview.as_mut()?.ready = None;
            self.restore_preview_origin();
            return None;
        }
        self.scan_preview(pattern).map(Effect::Search)
    }
    fn submit_preview(&mut self, query: Query) -> PreviewSubmission {
        let reuse = query.text.is_empty();
        let pattern = if reuse {
            let Some((pattern, _)) = self.repeat_query() else {
                self.report_search_error("No previous search".into());
                return PreviewSubmission::Inactive;
            };
            pattern
        } else {
            query
        };
        if self.document.len() > MAX_DOCUMENT_BYTES {
            self.report_search_error("Search: 16 MiB limit".into());
            return PreviewSubmission::Inactive;
        }
        let Some(preview) = self.view.search.preview.as_mut() else {
            return PreviewSubmission::Inactive;
        };
        preview.reuse = reuse;
        if preview.ready.as_ref().is_some_and(|(old, matches)| {
            *old == pattern && matches.revision == self.document.revision()
        }) {
            let (_, matches) = preview.ready.take().unwrap();
            return PreviewSubmission::Ready(pattern, matches);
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
            return PreviewSubmission::Ready(pattern, matches);
        }
        preview.submitted = true;
        self.scan_preview(pattern)
            .map_or(PreviewSubmission::Inactive, PreviewSubmission::Scan)
    }
    fn finish_preview(
        &mut self,
        pending: Pending,
        result: Result<Hits, String>,
    ) -> Option<(Query, Matches)> {
        let submitted = std::mem::take(&mut self.view.search.preview.as_mut().unwrap().submitted);
        let hits = match result {
            Ok(hits) if submitted => {
                return Some((
                    pending.pattern.clone(),
                    Matches {
                        revision: pending.revision,
                        hits,
                        last_hit: None,
                    },
                ));
            }
            Ok(hits) => hits,
            Err(error) => {
                // Incomplete regexes are normal while typing. Report errors only on Enter.
                self.restore_preview_origin();
                if submitted {
                    self.report_search_error(error);
                }
                return None;
            }
        };
        // Place each preview relative to the original view, not to where a
        // shorter prefix happened to scroll the document.
        self.restore_preview_origin();
        let last_hit = (!hits.ranges.is_empty()).then(|| {
            let index = match_index(&hits, pending.origin, None, pending.backward, pending.count);
            (index, hits.range(index).start)
        });
        self.view.search.preview.as_mut().unwrap().ready = Some((
            pending.pattern.clone(),
            Matches {
                revision: pending.revision,
                hits,
                // Only the preview position uses this hit, not the eventual jump.
                last_hit,
            },
        ));
        self.place_preview_hit();
        None
    }

    fn place_preview_hit(&mut self) {
        let Some(preview) = self.view.search.preview.as_mut().filter(|p| !p.suspended) else {
            return;
        };
        let Some((pattern, mut matches)) = preview.ready.take() else {
            return;
        };
        if let Some((index, _)) = matches.last_hit {
            self.land_on_search_hit(matches.hits.range(index).start, SearchAnchor::Caret);
            matches.last_hit = Some((index, self.view.cursor));
        }
        self.view.search.preview.as_mut().unwrap().ready = Some((pattern, matches));
    }

    fn finish_direct(&mut self, pending: Pending, result: Result<Hits, String>) {
        if pending.revision != self.document.revision()
            || pending.origin != self.view.cursor
            || self.modal.mode() != Mode::Normal
        {
            *self.message = "Search canceled (document or cursor changed)".into();
            return;
        }
        match result {
            Ok(hits) => {
                self.remember_view_search(
                    pending.pattern.clone(),
                    pending.backward,
                    matches!(pending.anchor, SearchAnchor::Repeat),
                );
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
            Err(error) => *self.message = error,
        }
    }
    fn repeat_query(&self) -> Option<(Query, bool)> {
        if let Some(accepted) = &self.accepted_search {
            accepted.query.clone()
        } else {
            self.view.search.query.clone()
        }
    }
    fn remember_view_search(&mut self, pattern: Query, backward: bool, repeat: bool) {
        if let Some(accepted) = &mut self.accepted_search {
            let document = self.window.document;
            if repeat && accepted.document != Some(document) {
                let text = pattern.word.as_deref().unwrap_or(&pattern.text);
                let label: String = text.chars().take(80).flat_map(char::escape_debug).collect();
                *self.message = format!("{}{}", if backward { '?' } else { '/' }, label);
            }
            accepted.document = Some(document);
            accepted.query = Some((pattern.clone(), backward));
        }
        self.view.search.query = Some((pattern, backward));
    }
    pub(super) fn cancel_search(&mut self) {
        self.view.search.cancel();
    }
    fn restore_preview_origin(&mut self) {
        restore_preview_origin(self.document, self.view);
    }
    pub(super) fn dismiss_search_preview(&mut self) {
        if self.view.search.preview.is_some() {
            self.cancel_search();
            self.restore_preview_origin();
            self.view.search.preview = None;
        }
    }
    pub(super) fn report_search_error(&mut self, error: String) {
        if let Some(preview) = self.view.search.preview.as_mut() {
            preview.feedback = Some(error.clone());
        }
        *self.message = error;
    }
    fn scan_preview(&mut self, pattern: Query) -> Option<SearchRequest> {
        let preview = self.view.search.preview.as_mut()?;
        preview.ready = None;
        preview.rescan = None;
        let (origin, backward, count) = (preview.cursor, preview.backward, preview.count);
        self.cancel_search();
        let request = self.scan_request(pattern.clone());
        self.view.search.pending = Some(Pending {
            macro_frames: Vec::new(),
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
    pub(super) fn replay_search(&mut self, search: RecordedSearch) -> Option<Effect> {
        self.cancel_search();
        self.search_from(
            Some(search.pattern),
            Some(search.backward),
            false,
            search.count,
            if search.reuse {
                SearchAnchor::Caret
            } else {
                SearchAnchor::Submitted
            },
        )
    }
    pub(super) fn repeat_search(&mut self, reverse: bool, count: usize) -> Option<Effect> {
        if self.view.search.pending.is_some() {
            return None;
        }
        // A cross-buffer pattern reminder is interactive feedback, not a
        // playback failure. Keep the same query and hit-ranking semantics.
        let anchor = if self.replaying_macro() {
            SearchAnchor::Caret
        } else {
            SearchAnchor::Repeat
        };
        self.search_from(None, None, reverse, count, anchor)
    }
    fn selected_pattern(&mut self) -> Option<(Query, usize)> {
        let selection = self.view.selection?;
        let range = if let Some(block) = self.view.visual_block(self.document) {
            if block.lines.start() != block.lines.end() {
                *self.message = "Search needs a contiguous selection".into();
                return None;
            }
            block.row(self.document, *block.lines.start()).0
        } else {
            selection.range(self.document, self.view.cursor)
        };
        if range.is_empty() {
            return None;
        }
        if range.len() > MAX_PATTERN_BYTES {
            *self.message = "Search limited to 4 KiB patterns".into();
            return None;
        }
        let pattern = Query::selection(self.document.slice(range.clone()));
        Some((pattern, range.end - 1))
    }
    pub(super) fn search_selection(&mut self) -> Option<Effect> {
        let (pattern, end) = self.selected_pattern()?;
        self.take_selection();
        self.search_from(
            Some(pattern),
            Some(false),
            false,
            1,
            SearchAnchor::Selection(end),
        )
    }
    pub(super) fn search_word(&mut self, backward: bool, count: usize) -> Option<Effect> {
        let Some((range, keyword)) = word_on_line(self.document, self.view.cursor) else {
            *self.message = "No word on this line".into();
            return None;
        };
        if range.len() > MAX_PATTERN_BYTES {
            *self.message = "Search limited to 4 KiB patterns".into();
            return None;
        }
        const WORD: &str = "[\\p{L}\\p{N}\\p{M}_]";
        let mut pattern = String::new();
        if keyword {
            let _ = write!(pattern, "(?<!{WORD})");
        }
        let word = self.document.slice(range.clone());
        for ch in word.chars() {
            if "\\.^$|?*+()[]{}".contains(ch) {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        if keyword {
            let _ = write!(pattern, "(?!{WORD})");
        }
        let mut query = Query::typed(SearchMode::Regex, pattern);
        query.word = Some(word.into());
        self.search_from(
            Some(query),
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
        case: SearchCase,
        text: String,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        let mut query = Query::typed(mode, text);
        query.case = case;
        self.search_from(
            Some(query),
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
        if self.modal.mode() != Mode::Normal || self.history_open {
            *self.message = "Search starts in normal mode".into();
            return None;
        }
        let (pattern, backward) = if let Some(pattern) = pattern.filter(|p| !p.text.is_empty()) {
            (pattern, direction.unwrap_or(false))
        } else if let Some((pattern, backward)) = self.repeat_query() {
            (pattern, direction.unwrap_or(backward))
        } else {
            *self.message = "No previous search".into();
            return None;
        };
        if pattern.text.len() > MAX_PATTERN_BYTES || self.document.len() > MAX_DOCUMENT_BYTES {
            *self.message = "Search limited to 4 KiB patterns and 16 MiB documents".into();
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
            self.remember_view_search(pattern, backward, matches!(anchor, SearchAnchor::Repeat));
            self.jump_search(backward ^ reverse, count, anchor);
            return None;
        }
        let request = self.scan_request(pattern.clone());
        self.view.search.pending = Some(Pending {
            macro_frames: Vec::new(),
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
        self.view.search.request(self.document, pattern)
    }
    fn jump_search(&mut self, backward: bool, count: usize, anchor: SearchAnchor) {
        if matches!(anchor, SearchAnchor::Submitted) {
            self.view.forget_search_hit();
            self.jump_search_from(backward, count, SearchAnchor::Caret, false);
        } else {
            self.jump_search_from(backward, count, anchor, true);
        }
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
            if self.message.is_empty() {
                *self.message = "Pattern not found".into();
            } else {
                self.message.push_str(": Pattern not found");
            }
            return;
        }
        let origin = self.view.cursor;
        let current = anchor.offset().unwrap_or(self.view.cursor);
        let from_caret = matches!(anchor, SearchAnchor::Caret | SearchAnchor::Repeat);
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
        self.search_jump = Some(origin);
    }
    fn land_on_search_hit(&mut self, offset: usize, anchor: SearchAnchor) {
        if self.document.is_pi() {
            self.view.pi_reading = true;
        }
        self.view.cursor = offset;
        self.view.desired_column = None;
        self.clamp_cursor();
        if matches!(anchor, SearchAnchor::Selection(_))
            && self.window.prepare(self.document, self.view, true)
        {
            return;
        }
        self.view.top_line = super::scroll::follow_search(
            self.view.top_line,
            self.cursor_line(),
            usize::from(self.window.area.height),
            self.document.line_count() - 1,
        );
        self.prepare_active_viewport();
    }

    fn accept_preview(
        &mut self,
        pattern: Query,
        mut matches: Matches,
        backward: bool,
        count: usize,
        reuse: bool,
    ) {
        self.remember_view_search(pattern, backward, reuse);
        if !reuse {
            matches.last_hit = None;
        }
        self.view.search.matches = Some(matches);
        self.jump_search_from(backward, count, SearchAnchor::Caret, reuse);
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
    pub(super) fn search_origin_or_cursor(&self) -> usize {
        self.search
            .preview
            .as_ref()
            .map_or(self.cursor, |preview| preview.cursor)
    }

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

impl Editor<'_> {
    pub(super) fn execute_search(&mut self, command: crate::editing::Command) -> Option<Effect> {
        use crate::editing::Command::*;
        match command {
            Search {
                pattern,
                backward,
                count,
            } => {
                self.cancel_search();
                self.search(Some(pattern), Some(backward), false, count)
            }
            RepeatSearch { reverse, count } => self.repeat_search(reverse, count),
            SearchSelection => self.search_selection(),
            SearchWord { backward, count } => {
                self.cancel_search();
                self.search_word(backward, count)
            }
            _ => None,
        }
    }
}

impl ModalTarget {
    pub(crate) fn direct_search_feedback(&self) -> Option<&'static str> {
        self.view.search.direct_feedback()
    }

    pub(crate) fn search_submission_pending(&self) -> bool {
        self.view
            .search
            .preview
            .as_ref()
            .is_some_and(|preview| preview.submitted)
    }

    pub(crate) fn search_prompt_feedback(&self) -> Option<&str> {
        let preview = self.view.search.preview.as_ref()?;
        if preview.submitted {
            Some("Esc: cancel search")
        } else {
            preview.feedback.as_deref()
        }
    }

    pub(super) fn handle_pending_search(
        &mut self,
        input: &crate::editing::Input,
        session: &mut EditSession<'_>,
    ) -> bool {
        use crate::editing::Input;
        if self.search_submission_pending() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.editor(session).dismiss_search_preview();
                self.close_search_prompt();
            }
            return true;
        }
        if self.direct_search_feedback().is_some() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.cancel_search();
                self.modal.cancel_pending();
                self.message.clear();
                self.editor(session).stop_recording("search canceled");
            }
            return true;
        }
        false
    }

    pub(super) fn set_local_search_preview_suspended(
        &mut self,
        suspended: bool,
        session: &mut EditSession<'_>,
    ) {
        let Some(preview) = &mut self.view.search.preview else {
            // A repeat or word search may still be running when the tree hides.
            if suspended && self.direct_search_feedback().is_some() {
                self.cancel_search();
            }
            return;
        };
        if preview.suspended == suspended {
            return;
        }
        preview.suspended = suspended;
        if suspended {
            // A reply arriving while hidden may fill the draft's results,
            // but must neither move the hidden caret nor accept the prompt.
            preview.submitted = false;
            restore_preview_origin(&self.document, &mut self.view);
        } else {
            self.editor(session).place_preview_hit();
        }
    }

    pub(super) fn dismiss_local_search(&mut self) {
        restore_preview_origin(&self.document, &mut self.view);
        self.view.search.preview = None;
        self.cancel_search();
        self.close_search_prompt();
    }

    pub(super) fn update_local_search(
        &mut self,
        mode: SearchMode,
        case: SearchCase,
        text: String,
        session: &mut EditSession<'_>,
    ) -> Option<Effect> {
        let mut query = Query::typed(mode, text);
        query.case = case;
        self.editor(session).update_preview(query)
    }

    pub(super) fn submit_local_search(
        &mut self,
        mode: SearchMode,
        case: SearchCase,
        text: String,
        session: &mut EditSession<'_>,
    ) -> Option<Effect> {
        if self.search_history.is_none() {
            let crate::editing::Command::Search {
                pattern,
                backward,
                count,
            } = self.modal.parse_prompt(&text)?
            else {
                return None;
            };
            self.close_search_prompt();
            let mut editor = self.editor(session);
            editor.invalidate_macro_recording();
            return editor.search_prompt_input(mode, case, pattern, backward, count);
        }
        let mut query = Query::typed(mode, text);
        query.case = case;
        match self.editor(session).submit_preview(query) {
            PreviewSubmission::Inactive => None,
            PreviewSubmission::Scan(request) => Some(Effect::Search(request)),
            PreviewSubmission::Ready(pattern, matches) => {
                self.accept_local_search(pattern, matches, session);
                None
            }
        }
    }

    fn accept_local_search(
        &mut self,
        pattern: Query,
        matches: Matches,
        session: &mut EditSession<'_>,
    ) {
        self.editor(session).restore_preview_origin();
        let Some(preview) = self.view.search.preview.take() else {
            return;
        };
        if !preview.reuse
            && let Some(history) = &mut self.search_history
        {
            history[pattern.mode.index()].remember(pattern.text.to_string());
        }
        self.close_search_prompt();
        self.message.clear();
        self.editor(session).accept_preview(
            pattern,
            matches,
            preview.backward,
            preview.count,
            preview.reuse,
        );
    }

    pub(super) fn finish_local_search(
        &mut self,
        response: SearchResponse,
        session: &mut EditSession<'_>,
    ) -> bool {
        let Some(pending) = self
            .view
            .search
            .pending
            .take_if(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
        else {
            let Some(prompt) = &mut self.prompt else {
                return false;
            };
            let target = &mut prompt.input.editor;
            let matched = target.finish_local_search(response, session);
            if matched {
                self.message.clone_from(&target.message);
            }
            return matched;
        };
        if self.view.search.preview.is_some() {
            if pending.revision != self.document.revision() {
                self.editor(session).dismiss_search_preview();
            } else if let Some((pattern, matches)) = self
                .editor(session)
                .finish_preview(pending, response.hits())
            {
                self.accept_local_search(pattern, matches, session);
            }
        } else {
            self.editor(session).finish_direct(pending, response.hits());
        }
        true
    }
}

impl Workspace {
    fn finish_local_search(&mut self, owner: super::InputOwner, response: SearchResponse) -> bool {
        use super::InputOwner;
        if owner == InputOwner::PiQuestion {
            return self.finish_pi_question_search(response);
        }
        if owner == InputOwner::PiQueue {
            return self.finish_pi_queue_search(response);
        }
        if owner == InputOwner::PiAnnotation {
            return self.finish_pi_annotation_search(response);
        }
        let quickfix_preview = owner == InputOwner::Picker
            && self.quickfix_buffer().is_some_and(|buffer| {
                let search = &buffer.view.search;
                search.preview.is_some()
                    && search
                        .pending
                        .as_ref()
                        .is_some_and(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
            });
        let pane = self.active_pane();
        let reader = owner == InputOwner::Preview && self.comparison_hunk_focused();
        let target = match owner {
            InputOwner::Preview if reader => self
                .preview
                .as_mut()
                .and_then(|preview| preview.comparison.as_mut())
                .map(|patch| &mut patch.buffer),
            InputOwner::Diff => self.panes.diff_target_mut(pane),
            _ if quickfix_preview => self.panes.quickfix_target_mut(),
            InputOwner::Quickfix => self.panes.quickfix_target_mut(),
            InputOwner::Prompt => self.prompt.as_mut().map(|prompt| prompt.editor.as_mut()),
            InputOwner::Picker => self
                .picker
                .as_mut()
                .map(|picker| picker.query_editor_mut().editor.as_mut()),
            InputOwner::ExplorationDialog => self.coverage_menu.revision_target_mut(),
            InputOwner::Refactor => self.refactor.rename_target_mut(),
            _ => None,
        };
        let Some(target) = target else { return false };
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        let matched = target.finish_local_search(response, &mut session);
        if matched
            && matches!(
                owner,
                InputOwner::Quickfix
                    | InputOwner::Diff
                    | InputOwner::Preview
                    | InputOwner::Prompt
                    | InputOwner::Refactor
                    | InputOwner::ExplorationDialog
            )
        {
            self.message.clone_from(&target.message);
        }
        matched
    }
}
