use super::{DocumentId, Effect, Mode, PaneId, PreviewContent, Workspace, picker::Picker};
use crate::{
    editing::LookupKind,
    lsp::{LookupRequest, LookupResponse, LookupResult, LookupTarget, Source},
};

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
}

impl LookupKind {
    pub(super) fn picker_title(self) -> &'static str {
        match self {
            Self::Definition => "Definitions",
            Self::References => "References",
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

    pub(super) fn request_lookup(&mut self, kind: LookupKind) -> Option<Effect> {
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
        self.lookups.serial = self.lookups.serial.wrapping_add(1);
        let id = self.lookups.serial;
        self.lookups.pending = Some((id, self.lookup_origin(), kind));
        self.message = if kind == LookupKind::Definition {
            "Looking up definition…".into()
        } else {
            format!("Looking up {}…", title.to_lowercase())
        };
        Some(Effect::Lookup(LookupRequest {
            id,
            kind,
            source,
            other_sources: self.other_lsp_sources(),
            cursor: self.view.cursor,
        }))
    }

    pub fn finish_lookup(&mut self, response: LookupResponse) -> Option<Effect> {
        let (id, origin, kind) = self.lookups.pending?;
        if id != response.id {
            return None;
        }
        self.lookups.pending = None;
        if origin != self.lookup_origin() || self.modal.mode() != Mode::Normal {
            self.message = lookup_canceled(kind);
            return None;
        }
        let title = kind.picker_title();
        match response.result {
            Err(error) if kind == LookupKind::Definition => {
                self.message = format!("Definition lookup failed: {error}")
            }
            Err(error) => self.message = format!("{title} lookup failed: {error}"),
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
