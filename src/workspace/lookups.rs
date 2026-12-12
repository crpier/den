use super::{DocumentId, Effect, PaneId, PreviewContent, Workspace, picker::Picker};
use crate::{
    editing::{Input, LookupKind},
    lsp::{Language, LookupRequest, LookupResponse, LookupResult, LookupTarget, Source},
};
use std::{ops::Range, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Origin {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    cursor: usize,
}

impl Origin {
    pub(super) fn same_view(self, other: Self) -> bool {
        self.pane == other.pane && self.document == other.document
    }
}

#[derive(Default)]
pub(super) struct LookupState {
    serial: u64,
    pub(super) pending: Option<(u64, Origin, LookupKind)>,
    pub(super) picker_origin: Option<(Origin, LookupKind)>,
    // An empty ring records a settled miss so idle scheduling doesn't retry it.
    occurrences: Option<(Origin, Vec<Range<usize>>)>,
}

impl LookupKind {
    pub(super) fn picker_title(self) -> &'static str {
        match self {
            Self::Definition => "Definitions",
            Self::References => "References",
            Self::OccurrencePreview | Self::Occurrences { .. } => "Symbol occurrences",
            Self::Implementations => "Implementations",
            Self::Symbols => "Document symbols",
            Self::Hover => "Symbol help",
        }
    }
}

impl Workspace {
    pub(super) fn lookup_origin(&self) -> Origin {
        Origin {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
            cursor: self.view.cursor,
        }
    }

    pub fn occurrence_lookup_pending(&self, id: u64) -> bool {
        matches!(self.lookups.pending, Some((pending, origin, kind))
            if kind.is_occurrence() && pending == id && origin == self.lookup_origin())
            && self.editor_navigation_focused()
    }

    pub(super) fn fence_occurrences(&mut self, input: &Input) {
        if matches!(self.lookups.pending, Some((_, _, kind)) if kind.is_occurrence()) {
            self.lookups.pending = None;
        }
        if !matches!(input, Input::Control('n' | 'p') | Input::Char('0'..='9')) {
            self.lookups.occurrences = None;
        }
    }

    // Both rendering and motion read this one validated list, never a fresh
    // server reply midway through a highlighted cycle.
    pub(crate) fn occurrence_highlights(&self) -> &[Range<usize>] {
        self.lookups
            .occurrences
            .as_ref()
            .filter(|(origin, _)| {
                *origin == self.lookup_origin() && self.editor_navigation_focused()
            })
            .map_or(&[], |(_, ranges)| ranges)
    }

    pub fn occurrence_preview_target(&self) -> Option<(&Path, u64)> {
        if self.lookups.pending.is_some()
            || !self.modal.is_idle_normal()
            || !self.editor_navigation_focused()
            || self
                .lookups
                .occurrences
                .as_ref()
                .is_some_and(|(origin, _)| *origin == self.lookup_origin())
            || self.document.len() > crate::lsp::occurrences::MAX_BYTES
        {
            return None;
        }
        let path = self
            .document
            .path()
            .filter(|path| Language::for_path(path) == Some(Language::Rust))?;
        let cursor = self.view.cursor;
        if cursor >= self.document.len() {
            return None;
        }
        // A cheap skip for punctuation/whitespace, not a symbol resolver.
        let text = self
            .document
            .slice(cursor..self.document.next_grapheme(cursor));
        text.starts_with(|ch: char| ch == '_' || ch.is_alphanumeric() || !ch.is_ascii())
            .then_some((path, self.document.revision()))
    }

    pub fn request_occurrence_preview(&mut self) -> Option<LookupRequest> {
        self.occurrence_preview_target()?;
        let source = Source::from_document(&self.document)?;
        Some(self.begin_lookup(LookupKind::OccurrencePreview, source, Vec::new()))
    }

    fn jump_occurrence(&mut self, backward: bool, count: usize) {
        let ring = self.occurrence_highlights();
        let Some(origin) = ring
            .iter()
            .position(|range| range.contains(&self.view.cursor))
        else {
            return;
        };
        let len = ring.len();
        let distance = count % len;
        if distance == 0 {
            return;
        }
        let index = if backward {
            (origin + len - distance) % len
        } else {
            (origin + distance) % len
        };
        let offset = ring[index].start;
        let departure = self.current_location();
        self.land_at(offset);
        self.record_jump(departure);
        self.view.forget_search_hit();
        let origin = self.lookup_origin();
        if let Some((cached_origin, _)) = &mut self.lookups.occurrences {
            *cached_origin = origin;
        }
    }

    pub(super) fn request_lookup(&mut self, kind: LookupKind) -> Option<Effect> {
        if kind == LookupKind::Hover
            && (self.open_rich_image_preview() || self.peek_pi_annotation())
        {
            return None;
        }
        if let LookupKind::Occurrences { backward, count } = kind {
            if !self.editor_navigation_focused() {
                return None;
            }
            if self
                .document
                .path()
                .and_then(crate::lsp::Language::for_path)
                != Some(crate::lsp::Language::Rust)
            {
                self.message =
                    "Symbol occurrence jumps require rust-analyzer in a Rust buffer".into();
                return None;
            }
            if self.document.len() > crate::lsp::occurrences::MAX_BYTES {
                self.message = "Rust buffer is too large for symbol occurrence jumps".into();
                return None;
            }
            if !self.occurrence_highlights().is_empty() {
                self.jump_occurrence(backward, count);
                return None;
            }
        }
        if kind == LookupKind::Hover && self.open_pi_tool_result() {
            return None;
        }
        if kind == LookupKind::Hover
            && let Some(reader) = self.document.rendered_markdown()
        {
            if let Some(target) = reader.link_at(self.view.cursor) {
                self.message.clear();
                self.show_preview(PreviewContent::LinkDestination(display_link_destination(
                    target,
                )));
            } else {
                self.message = "No link under the caret".into();
            }
            return None;
        }
        let title = kind.picker_title();
        let Some(source) = Source::from_document(&self.document) else {
            self.message = if kind == LookupKind::Definition {
                "Go to definition requires a named Rust or Python buffer".into()
            } else if kind == LookupKind::Hover {
                "Symbol help requires a named Rust or Python buffer".into()
            } else {
                format!("{title} require a named Rust or Python buffer")
            };
            return None;
        };
        if source.text.byte_len() > crate::lsp::MAX_SOURCE {
            self.message = if kind == LookupKind::Definition {
                "Buffer is too large for go to definition".into()
            } else {
                format!("Buffer is too large for {}", title.to_lowercase())
            };
            return None;
        }
        self.message = if kind == LookupKind::Definition {
            "Looking up definition…".into()
        } else if matches!(kind, LookupKind::Occurrences { .. }) {
            String::new()
        } else {
            format!("Looking up {}…", title.to_lowercase())
        };
        Some(Effect::Lookup(self.begin_lookup(
            kind,
            source,
            self.other_lsp_sources(),
        )))
    }

    fn begin_lookup(
        &mut self,
        kind: LookupKind,
        source: Source,
        other_sources: Vec<Source>,
    ) -> LookupRequest {
        self.lookups.serial = self.lookups.serial.wrapping_add(1);
        let id = self.lookups.serial;
        self.lookups.pending = Some((id, self.lookup_origin(), kind));
        LookupRequest {
            id,
            kind,
            source,
            other_sources,
            cursor: self.view.cursor,
        }
    }

    pub fn finish_lookup(&mut self, response: LookupResponse) -> Option<Effect> {
        let (id, origin, kind) = self.lookups.pending?;
        if id != response.id {
            return None;
        }
        self.lookups.pending = None;
        if origin != self.lookup_origin() || !self.editor_navigation_focused() {
            if !kind.is_occurrence() {
                self.message = lookup_canceled(kind);
            }
            return None;
        }
        let title = kind.picker_title();
        match response.result {
            Err(error) if kind == LookupKind::Definition => {
                self.message = format!("Definition lookup failed: {error}")
            }
            Err(_) if kind == LookupKind::OccurrencePreview => {
                self.lookups.occurrences = Some((origin, Vec::new()));
            }
            Err(error) => self.message = format!("{title} lookup failed: {error}"),
            Ok(LookupResult::OccurrenceRing(ring)) => {
                self.lookups.occurrences = Some((origin, ring));
                if let LookupKind::Occurrences { backward, count } = kind {
                    self.jump_occurrence(backward, count);
                }
            }
            Ok(LookupResult::Hover(text)) if text.is_empty() => {
                self.message = "No symbol help here".into();
            }
            Ok(LookupResult::Hover(text)) => {
                self.message.clear();
                self.show_preview(PreviewContent::Symbol(text));
            }
            Ok(LookupResult::Targets(results)) if results.is_empty() => {
                self.message = if kind == LookupKind::Definition {
                    "No definition found".into()
                } else {
                    format!("No {} found", title.to_lowercase())
                };
            }
            Ok(LookupResult::Targets(results))
                if results.len() == 1 && kind == LookupKind::Definition =>
            {
                return self.open_lookup(&results[0], None, kind);
            }
            Ok(LookupResult::Targets(results)) => {
                self.lookups.picker_origin = Some((origin, kind));
                self.picker = Some(Picker::lookup(kind, results));
                self.message.clear();
            }
        }
        None
    }

    pub(super) fn accept_lookup(
        &mut self,
        target: &LookupTarget,
        split: Option<crate::editing::panes::Axis>,
    ) -> Option<Effect> {
        let (origin, kind) = self.lookups.picker_origin?;
        if origin != self.lookup_origin() {
            self.message = lookup_canceled(kind);
            return None;
        }
        self.open_lookup(target, split, kind)
    }
}

fn display_link_destination(target: &str) -> String {
    if target.is_empty() {
        return "(empty destination)".into();
    }
    let mut display = String::new();
    for ch in target.chars() {
        // Show invisible controls rather than letting an untrusted target
        // hide or visually reorder the destination the reader is checking.
        if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            display.extend(ch.escape_default());
        } else {
            display.push(ch);
        }
    }
    display
}

fn lookup_canceled(kind: LookupKind) -> String {
    if kind == LookupKind::Definition {
        "Definition lookup canceled (document changed)".into()
    } else {
        format!("{} lookup canceled (document changed)", kind.picker_title())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exploration_picker_keeps_input_when_a_lookup_replies_at_the_same_origin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.rs");
        std::fs::write(&path, "fn example() {}\n").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        let Some(Effect::Lookup(request)) = workspace.request_lookup(LookupKind::Hover) else {
            panic!("expected a lookup request");
        };
        let origin = workspace.lookup_origin();
        // Install the picker without a new key: the request's serial,
        // document, revision and caret are all still current.
        workspace.open_exploration_menu();
        assert!(workspace.lookup_origin() == origin);
        assert!(workspace.coverage_menu_open());
        assert!(
            workspace
                .finish_lookup(LookupResponse {
                    id: request.id,
                    result: Ok(LookupResult::Hover("late symbol help".into())),
                })
                .is_none()
        );
        assert!(workspace.preview().is_none());
        assert!(workspace.lookup_origin() == origin);
        workspace.handle(Input::Char('x'));
        assert_eq!(workspace.picker().unwrap().query(), "x");
    }
}
