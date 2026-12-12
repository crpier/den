//! Ex substitution plans own one immutable source revision. The same edits
//! drive the inline projection and the eventual (possibly filtered) transaction.
use super::{Effect, MAX_DOCUMENT_BYTES, SearchAnchor, SearchRequest, SearchTask, Workspace};
use crate::{
    document::{Document, Edit, Transaction},
    editing::{Input, MAX_PATTERN_BYTES},
    workspace::{DocumentView, document_commands::DocumentCommandTarget, viewport::ViewportTarget},
};
use crop::Rope;
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(in crate::workspace) const VISUAL_RANGE: &str = "'<,'>";
pub(in crate::workspace) fn is_substitution(text: &str) -> bool {
    Spec::command(text).is_some()
}

const MAX_REPLACEMENTS: usize = 4096;
const USAGE: &str = "Use :s/pattern/replacement/[gc]";

enum Scope {
    Line,
    Buffer,
    Visual,
}

struct Spec {
    scope: Scope,
    pattern: String,
    replacement: Vec<Replacement>,
    global: bool,
    confirm: bool,
}

enum Replacement {
    Text(String),
    Match,
}

impl Spec {
    fn command(text: &str) -> Option<(Scope, &str)> {
        let text = text.trim_start();
        let (scope, command) = if let Some(command) = text.strip_prefix('%') {
            (Scope::Buffer, command)
        } else if let Some(command) = text.strip_prefix(VISUAL_RANGE) {
            (Scope::Visual, command)
        } else {
            (Scope::Line, text)
        };
        let rest = command.trim_start().strip_prefix('s')?;
        // :sp, :split, :stop, etc. are separate commands, not substitutions.
        if rest.starts_with(char::is_alphanumeric) {
            return None;
        }
        Some((scope, rest))
    }

    fn fields(scope: Scope, rest: &str) -> Result<Self, String> {
        let delimiter = rest.chars().next().ok_or(USAGE)?;
        if !delimiter.is_ascii_punctuation() || matches!(delimiter, '\\' | '"' | '|') {
            return Err(USAGE.into());
        }
        let (pattern, rest) = field(&rest[1..], delimiter, true);
        let (replacement, flags) = field(rest.ok_or(USAGE)?, delimiter, false);
        if pattern.len() > MAX_PATTERN_BYTES || replacement.len() > MAX_PATTERN_BYTES {
            return Err("Substitute limited to 4 KiB per pattern and replacement".into());
        }
        let (mut global, mut confirm) = (false, false);
        for flag in flags.unwrap_or_default().trim().chars() {
            match flag {
                'g' if !global => global = true,
                'c' if !confirm => confirm = true,
                _ => {
                    return Err(format!(
                        "Unsupported substitute flag: {flag:?} · use g or c"
                    ));
                }
            }
        }
        Ok(Self {
            scope,
            pattern,
            replacement: replacement_parts(&replacement)?,
            global,
            confirm,
        })
    }
}

/// Find the next unescaped delimiter. Keep pattern escapes for PCRE, and
/// remove escaped replacement delimiters unless the replacement parser needs them.
fn field(text: &str, delimiter: char, pattern: bool) -> (String, Option<&str>) {
    let mut field = String::new();
    let mut chars = text.char_indices();
    while let Some((at, ch)) = chars.next() {
        if ch == delimiter {
            return (field, Some(&text[at + 1..]));
        }
        if ch == '\\'
            && let Some((_, next)) = chars.next()
        {
            if pattern || next != delimiter || next == '&' {
                field.push(ch);
            }
            field.push(next);
        } else {
            field.push(ch);
        }
    }
    (field, None)
}

fn replacement_parts(text: &str) -> Result<Vec<Replacement>, String> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => {
                if !literal.is_empty() {
                    parts.push(Replacement::Text(std::mem::take(&mut literal)));
                }
                parts.push(Replacement::Match);
            }
            '\\' => match chars.next() {
                Some('t') => literal.push('\t'),
                Some(ch @ ('\\' | '&')) => literal.push(ch),
                Some(ch) => {
                    return Err(format!("Unsupported substitute replacement escape: \\{ch}"));
                }
                None => return Err("Incomplete substitute replacement escape".into()),
            },
            _ => literal.push(ch),
        }
    }
    if !literal.is_empty() {
        parts.push(Replacement::Text(literal));
    }
    Ok(parts)
}

pub(super) struct Scan {
    bytes: Range<usize>,
    pattern: String,
    insensitive: bool,
    replacement: Vec<Replacement>,
    global: bool,
}

pub(super) struct Plan {
    edits: Vec<Edit>,
    projected: Box<Document>,
    highlights: Vec<Range<usize>>,
}

impl Scan {
    pub(super) fn run(&self, snapshot: &Rope, canceled: &AtomicBool) -> Result<Plan, String> {
        let check_canceled = || -> Result<(), String> {
            if canceled.load(Ordering::Relaxed) {
                Err("Substitute canceled".into())
            } else {
                Ok(())
            }
        };
        check_canceled()?;
        let source = snapshot.byte_slice(self.bytes.clone()).to_string();
        let prefix = self.bytes.start;
        let ranges = super::pcre::line_ranges(
            &self.pattern,
            &source,
            canceled,
            self.global,
            self.insensitive,
            MAX_REPLACEMENTS,
        )?;
        if ranges.is_empty() {
            return Err("Pattern not found".into());
        }
        let mut edits = Vec::with_capacity(ranges.len());
        let mut highlights = Vec::with_capacity(ranges.len());
        let mut projected = snapshot.byte_slice(..prefix).to_string();
        let mut previous = 0;
        let mut replacement_bytes = 0;
        for range in ranges {
            check_canceled()?;
            let original = &source[range.clone()];
            let absolute = prefix + range.start..prefix + range.end;
            if !snapshot.is_grapheme_boundary(absolute.start)
                || !snapshot.is_grapheme_boundary(absolute.end)
            {
                return Err("Substitute would split a grapheme or CRLF".into());
            }
            let mut replacement = String::new();
            for part in &self.replacement {
                let piece = match part {
                    Replacement::Text(text) => text,
                    Replacement::Match => original,
                };
                replacement_bytes += piece.len();
                if replacement_bytes > MAX_DOCUMENT_BYTES {
                    return Err("Substitute replacement output exceeds 16 MiB".into());
                }
                replacement.push_str(piece);
            }
            projected.push_str(&source[previous..range.start]);
            let start = projected.len();
            projected.push_str(&replacement);
            if replacement != original {
                highlights.push(start..projected.len());
            }
            edits.push(Edit {
                range: absolute,
                text: replacement,
            });
            previous = range.end;
        }
        projected.push_str(&source[previous..]);
        let suffix = snapshot.byte_slice(self.bytes.end..);
        for chunk in suffix.chunks() {
            projected.push_str(chunk);
        }
        check_canceled()?;
        Ok(Plan {
            edits,
            projected: Box::new(Document::from_text(&projected)),
            highlights,
        })
    }
}

pub(super) struct Draft {
    text: String,
    confirm: bool,
    phase: Phase,
}

enum Phase {
    Pending(PendingScan),
    Preview(Plan),
    Review(Review),
    Error(String),
}

struct Review {
    total: usize,
    remaining: std::vec::IntoIter<Edit>,
    chosen: Vec<Edit>,
}

impl Review {
    fn current(&self) -> Option<&Edit> {
        self.remaining.as_slice().first()
    }
}

struct PendingScan {
    token: Arc<AtomicBool>,
    submitted: bool,
}

impl Drop for PendingScan {
    fn drop(&mut self) {
        self.token.store(true, Ordering::Relaxed);
    }
}

impl Workspace {
    fn substitution(&self) -> Option<&Draft> {
        let preview = self.view.search.preview.as_ref()?;
        (preview.revision == self.document.revision()).then_some(preview.substitution.as_ref()?)
    }

    fn substitution_mut(&mut self) -> Option<&mut Draft> {
        self.view.search.preview.as_mut()?.substitution.as_mut()
    }

    pub(in crate::workspace) fn update_substitution(
        &mut self,
        text: String,
        submit: bool,
    ) -> Option<Effect> {
        if self.choosing_save_path() || self.modal.prompt_prefix() != ':' {
            return None;
        }
        if self.substitution().is_some_and(|draft| draft.text == text) {
            if submit {
                self.submit_substitution();
            }
            return None;
        }
        let Some((scope, rest)) = Spec::command(&text) else {
            if self.substitution().is_some() {
                self.dismiss_search_preview();
            }
            return None;
        };
        let target = self.document_command_target();
        // Preserve the comparison-specific error when Quickfix is opened over
        // an already read-only comparison; it still cannot act on either text.
        if target.is_comparison_text()
            || target == DocumentCommandTarget::Quickfix && self.diff_tool_focus()
        {
            if submit {
                self.message = "Comparison text is read-only".into();
            }
            return None;
        }
        if self.substitution().is_none() {
            self.begin_search_preview(false, 1);
        }
        let (confirm, phase, effect) =
            match Spec::fields(scope, rest).and_then(|spec| self.substitution_scan(target, spec)) {
                Ok((scan, confirm)) => {
                    let request = SearchRequest::for_task(
                        &mut self.view.search.snapshot,
                        &self.document,
                        SearchTask::Substitute(scan),
                    );
                    let phase = Phase::Pending(PendingScan {
                        token: Arc::clone(&request.canceled),
                        submitted: submit,
                    });
                    (confirm, phase, Some(Effect::Search(request)))
                }
                Err(error) => (false, Phase::Error(error), None),
            };
        self.view.search.preview.as_mut()?.substitution = Some(Draft {
            text,
            confirm,
            phase,
        });
        effect
    }

    fn substitution_scan(
        &self,
        target: DocumentCommandTarget,
        spec: Spec,
    ) -> Result<(Scan, bool), String> {
        if !matches!(
            target,
            DocumentCommandTarget::Item(id)
                if self.open_item(id).is_some_and(|item| item.allows_substitution())
        ) {
            return Err("Substitute needs an editable document".into());
        }
        if self.document.len() > MAX_DOCUMENT_BYTES {
            return Err("Substitute limited to 16 MiB documents".into());
        }
        let bytes = match spec.scope {
            Scope::Line => {
                let line = self.cursor_line();
                self.document.line_start(line)..self.document.line_end(line)
            }
            // A final newline terminates a line, not an extra Ex buffer row.
            Scope::Buffer => {
                0..self
                    .document
                    .line_end(self.document.snapshot().line_len().saturating_sub(1))
            }
            Scope::Visual => {
                let selection = self
                    .view
                    .selection
                    .ok_or("Substitute range needs an active Visual selection")?;
                let anchor = self.document.line_of(selection.anchor);
                let cursor = self.cursor_line();
                self.document.line_start(anchor.min(cursor))
                    ..self.document.line_end(anchor.max(cursor))
            }
        };
        let (pattern, insensitive) = if spec.pattern.is_empty() {
            self.repeat_query()
                .ok_or("No previous local search")?
                .0
                .substitute_pattern()?
        } else {
            (spec.pattern, false)
        };
        Ok((
            Scan {
                bytes,
                pattern,
                insensitive,
                replacement: spec.replacement,
                global: spec.global,
            },
            spec.confirm,
        ))
    }

    pub(super) fn finish_substitution(
        &mut self,
        token: &Arc<AtomicBool>,
        result: Result<Plan, String>,
    ) {
        if self.substitution().is_none() {
            return;
        }
        let owns_prompt = self.input_owner() == crate::workspace::InputOwner::Prompt;
        let Some(draft) = self.substitution_mut() else {
            return;
        };
        let Phase::Pending(PendingScan {
            token: expected,
            submitted,
        }) = &draft.phase
        else {
            return;
        };
        if !Arc::ptr_eq(expected, token) {
            return;
        }
        let submitted = *submitted;
        draft.phase = match result {
            Ok(plan) => Phase::Preview(plan),
            Err(error) => Phase::Error(error),
        };
        if submitted && owns_prompt {
            self.submit_substitution();
        }
    }

    fn submit_substitution(&mut self) {
        let Some(preview) = &mut self.view.search.preview else {
            return;
        };
        if let Some(Draft {
            phase: Phase::Pending(pending),
            ..
        }) = &mut preview.substitution
        {
            pending.submitted = true;
            return;
        }
        let Some(Draft {
            text,
            confirm,
            phase: Phase::Preview(Plan { edits, .. }),
        }) = preview
            .substitution
            .take_if(|draft| matches!(draft.phase, Phase::Preview(_)))
        else {
            return;
        };
        self.remember_substitution(text.clone());
        if confirm {
            let review = Review {
                total: edits.len(),
                remaining: edits.into_iter(),
                chosen: Vec::new(),
            };
            if let Some(preview) = &mut self.view.search.preview {
                preview.substitution = Some(Draft {
                    text,
                    confirm,
                    phase: Phase::Review(review),
                });
            }
            self.reveal_substitute_hit();
        } else {
            self.apply_substitution(edits);
        }
    }

    pub(in crate::workspace) fn repeat_substitution(&mut self, text: String) -> Option<Effect> {
        self.open_prompt(':', 1);
        let prompt = self.prompt.as_mut()?;
        prompt.recall(
            text.clone(),
            &mut crate::workspace::modal_target::EditSession::new(
                &mut self.registers,
                &mut self.macro_slots,
                &mut self.usage.delta,
            ),
        );
        self.update_substitution(text, true)
    }

    pub(in crate::workspace) fn dismiss_search_for_context_change(&mut self) {
        let substituting = self.substitution().is_some();
        self.dismiss_search_preview();
        if substituting {
            self.take_selection();
            self.close_search_prompt();
        }
    }

    /// The frontend should hold non-cancel input until the scan resolves, then
    /// deliver it in order to the review, the corrected draft, or the editor.
    pub fn substitution_submission_pending(&self) -> bool {
        self.substitution().is_some_and(|draft| {
            matches!(
                draft.phase,
                Phase::Pending(PendingScan {
                    submitted: true,
                    ..
                })
            )
        })
    }

    pub(crate) fn reviewing_substitution(&self) -> bool {
        self.substitution()
            .is_some_and(|draft| matches!(draft.phase, Phase::Review(_)))
    }

    pub(super) fn invalidate_substitution_after_reload(&mut self) -> bool {
        let Some(Draft { text, .. }) = self
            .view
            .search
            .preview
            .as_mut()
            .and_then(|preview| preview.substitution.take())
        else {
            return false;
        };
        self.dismiss_search_preview();
        if let Some(prompt) = &mut self.prompt {
            prompt.visual_origin = None;
        }
        self.begin_search_preview(false, 1);
        if let Some(preview) = &mut self.view.search.preview {
            preview.substitution = Some(Draft {
                text,
                confirm: false,
                phase: Phase::Error(
                    "Substitute canceled: document changed · Ctrl-c dismiss".into(),
                ),
            });
        }
        true
    }

    pub(crate) fn substitution_feedback(&self) -> Option<String> {
        match &self.substitution()?.phase {
            Phase::Pending(PendingScan {
                submitted: false, ..
            }) => Some("Previewing substitution…".into()),
            Phase::Pending(PendingScan {
                submitted: true, ..
            }) => Some("Finding substitutions… Esc cancels".into()),
            Phase::Error(error) => Some(error.clone()),
            Phase::Review(review) => Some(format!(
                "{}/{} · y replace · n skip · a all · Esc cancel",
                review.total - review.remaining.len() + 1,
                review.total,
            )),
            Phase::Preview(_) => None,
        }
    }

    fn current_substitution(&self) -> Option<&Edit> {
        let Phase::Review(review) = &self.substitution()?.phase else {
            return None;
        };
        review.current()
    }

    pub(crate) fn substitute_hit(&self) -> Option<&Range<usize>> {
        Some(&self.current_substitution()?.range)
    }

    pub(crate) fn substitute_review_detail(&self) -> Option<String> {
        let edit = self.current_substitution()?;
        let snapshot = self.document.snapshot();
        let old = excerpt(snapshot.byte_slice(edit.range.clone()).chars());
        let new = excerpt(edit.text.chars());
        Some(format!("{old:?} → {new:?}"))
    }

    pub(crate) fn substitution_projection(
        &self,
    ) -> Option<(&Document, DocumentView, &[Range<usize>])> {
        let Phase::Preview(plan) = &self.substitution()?.phase else {
            return None;
        };
        let document = &plan.projected;
        let highlights = &plan.highlights;
        let area = self.active_edit_area();
        let origin = self.view.top_line;
        let first = highlights.first()?;
        let nearest = highlights
            .get(highlights.partition_point(|range| range.start < document.line_start(origin)))
            .filter(|range| document.line_of(range.start) < origin + usize::from(area.height))
            .unwrap_or(first);
        let mut cursor = nearest.start;
        let snapshot = document.snapshot();
        while !snapshot.is_grapheme_boundary(cursor) {
            cursor -= 1;
        }
        let mut view = DocumentView {
            cursor,
            top_line: origin,
            left_column: self.view.left_column,
            ..DocumentView::default()
        };
        let pane = self.active_pane();
        let id = self.active_document_id();
        let wraps = self.pane_wraps(pane);
        if !view.prepare_viewport_at(
            document,
            id,
            area,
            wraps,
            ViewportTarget::VisibleSearchHit,
            0,
        ) {
            view.prepare_viewport_at(document, id, area, wraps, ViewportTarget::Follow(None), 0);
        }
        Some((document, view, highlights))
    }

    fn reveal_substitute_hit(&mut self) {
        if let Some(offset) = self.substitute_hit().map(|range| range.start) {
            self.land_on_search_hit(offset, SearchAnchor::Selection(offset));
        }
    }

    pub(in crate::workspace) fn handle_substitution_input(&mut self, input: &Input) -> bool {
        if !self.reviewing_substitution() && !self.substitution_submission_pending() {
            return false;
        }
        if matches!(input, Input::Escape | Input::Control('c'))
            || self.reviewing_substitution() && *input == Input::Char('q')
        {
            let visual = self.prompt.as_ref().and_then(|prompt| prompt.visual_origin);
            self.dismiss_search_preview();
            self.prompt = None;
            self.restore_prompt_mode(visual);
            return true;
        }
        let Some(draft) = self.substitution_mut() else {
            return true;
        };
        let Phase::Review(review) = &mut draft.phase else {
            return true;
        };
        match input {
            Input::Char('y') => review.chosen.extend(review.remaining.next()),
            Input::Char('n') => {
                review.remaining.next();
            }
            Input::Char('a') => review.chosen.extend(review.remaining.by_ref()),
            _ => return true,
        }
        if review.remaining.len() == 0 {
            let edits = std::mem::take(&mut review.chosen);
            self.apply_substitution(edits);
        } else {
            self.reveal_substitute_hit();
        }
        true
    }

    fn apply_substitution(&mut self, mut edits: Vec<Edit>) {
        self.dismiss_search_preview();
        self.take_selection();
        self.close_search_prompt();
        let snapshot = self.document.snapshot();
        edits.retain(|edit| snapshot.byte_slice(edit.range.clone()) != edit.text.as_str());
        let Some(after) = edits.first().map(|edit| edit.range.start) else {
            self.message = "No changes".into();
            return;
        };
        let count = edits.len();
        edits.reverse(); // Earlier edits retain their original byte offsets.
        if self.apply_edits(Transaction { edits }, after) {
            self.message = format!("Replaced {count}");
        }
    }
}

fn excerpt(mut chars: impl Iterator<Item = char>) -> String {
    let mut text: String = chars.by_ref().take(16).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::{
            Command,
            panes::{Axis, PaneCommand},
        },
        workspace::SearchWorker,
    };

    #[test]
    fn switching_buffers_drops_the_substitution_and_ignores_its_reply() {
        let source = "old old";
        let mut w = Workspace::new(Document::from_text(source));
        w.layout_panes(80, 20);
        let original = w.active_document_id();
        w.execute(Command::Pane(PaneCommand::Open {
            path: None,
            split: Some(Axis::Rows),
        }));
        let other = w.active_document_id();
        assert_ne!(other, original);
        assert!(w.focus_buffer_window(original));
        w.handle(Input::Char(':'));
        let Some(Effect::Search(scan)) = w.handle(Input::Paste("%s/old/new/g".into())) else {
            panic!("expected a substitution scan");
        };
        let reply = SearchWorker::default().run(scan);
        w.handle(Input::Enter);
        assert!(w.focus_buffer_window(other));
        w.finish_search(reply);
        assert!(w.document.is_empty());
        assert!(w.prompt().is_none());
        assert!(w.focus_buffer_window(original));
        assert_eq!(w.document.snapshot().to_string(), source);
        assert!(w.prompt().is_none());
    }
}
