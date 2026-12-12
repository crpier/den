//! Shared draft limits and explicit, non-sending choices for agent prompts.
use crate::{
    editing::{Input, selection::SelectionKind},
    workspace::{Effect, Workspace, nest, pi},
};

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Destination {
    Pi { generation: u64 },
    Nest { id: u64, fork: bool },
}

pub(in crate::workspace) enum AgentChoice {
    ClosePi,
    Annotation {
        destination: Destination,
        excerpt: Option<String>,
        reference: Option<String>,
        unsaved: bool,
    },
}

impl Workspace {
    pub(crate) fn draft_capacity(&self) -> Option<usize> {
        let limit = if self.document.is_pi_draft() {
            pi::MAX_DRAFT_BYTES
        } else if self.document.is_nest_draft() {
            nest::MAX_DRAFT_BYTES
        } else {
            return None;
        };
        Some(limit.saturating_sub(self.document.len()))
    }

    pub(in crate::workspace) fn retain_agent_draft(&mut self) {
        if self.document.is_nest_draft() {
            self.park_nest_draft();
        }
        self.message = "Draft kept in memory only; nothing sent".into();
    }

    pub(crate) fn agent_choice_rows(&self) -> Option<Vec<&'static str>> {
        let mut rows = match self.agent_choice.as_ref()? {
            AgentChoice::ClosePi => vec![
                "Close Pi session?",
                "k Keep draft in memory",
                "d Discard draft",
            ],
            AgentChoice::Annotation {
                destination,
                excerpt,
                reference,
                unsaved,
            } => {
                let mut rows = vec![match destination {
                    Destination::Pi { .. } => "Pi quote won't fit",
                    Destination::Nest { .. } => "Nest quote won't fit",
                }];
                if excerpt.is_some() {
                    rows.push("e Excerpt from start");
                }
                if reference.is_some() {
                    rows.push("r File and lines only");
                    if *unsaved {
                        rows.push("r omits unsaved edits!");
                    }
                }
                rows
            }
        };
        rows.push("Esc Cancel");
        Some(rows)
    }

    pub(in crate::workspace) fn agent_choice_input(&mut self, input: Input) -> Option<Effect> {
        if matches!(input, Input::Escape | Input::Control('c')) {
            self.agent_choice = None;
            return None;
        }
        if !self.close_choices_visible() {
            return None;
        }
        match (self.agent_choice.as_ref()?, input) {
            (AgentChoice::ClosePi, Input::Char(key @ ('k' | 'd'))) => {
                self.agent_choice = None;
                self.close_pi_draft(key == 'd')
            }
            (
                AgentChoice::Annotation {
                    destination,
                    excerpt,
                    reference,
                    ..
                },
                Input::Char(key @ ('e' | 'r')),
            ) => {
                let quote = if key == 'e' { excerpt } else { reference }.clone()?;
                let destination = *destination;
                self.agent_choice = None;
                self.apply_annotation(destination, quote)
            }
            _ => None,
        }
    }

    pub(super) fn quote_selection(
        &mut self,
        destination: Destination,
        used: usize,
    ) -> Option<Effect> {
        let selection = self.view.selection?;
        if selection.kind == SelectionKind::Blockwise {
            self.message = "Use a characterwise or linewise selection for an annotation".into();
            return None;
        }
        let range = selection.range(&self.document, self.view.cursor);
        if range.is_empty() {
            self.message = "Select nonempty text for an annotation".into();
            return None;
        }
        let limit = match destination {
            Destination::Pi { .. } => pi::MAX_DRAFT_BYTES,
            Destination::Nest { .. } => nest::MAX_DRAFT_BYTES,
        };
        let room = limit.saturating_sub(used + if used == 0 { 0 } else { 2 });
        let line = self.document.line_of(range.start) + 1;
        let source = match destination {
            Destination::Nest { id, .. } if self.document.is_nest() => {
                format!("Nest branch #{id} · rendered transcript line {line}")
            }
            _ => self.document.local_source_path().map_or_else(
                || format!("Selected text:{line}"),
                |path| format!("{}:{line}", path.display()),
            ),
        };
        let source = source.replace(char::is_control, " ");
        // Never materialize the whole selection when quoting a large buffer.
        let mut end = range.end.min(range.start + room);
        let snapshot = self.document.snapshot();
        while !snapshot.is_char_boundary(end) {
            end -= 1;
        }
        let text = self.document.slice(range.start..end);
        let quote = |text: &str, clipped| {
            let fence = super::pi::annotations::tilde_fence(text);
            let newline = if text.ends_with('\n') { "" } else { "\n" };
            let note = if clipped { " (excerpt)" } else { "" };
            let mut quote =
                format!("Annotation from {source}{note}:\n\n{fence}\n{text}{newline}{fence}\n");
            if matches!(destination, Destination::Nest { .. }) {
                quote.push('\n');
            }
            quote
        };
        if end == range.end {
            let full = quote(&text, false);
            if full.len() <= room {
                return self.apply_annotation(destination, full);
            }
        }
        // Account for Markdown fence growth as well as UTF-8 and the header.
        let prefix = |mut len: usize| {
            while !text.is_char_boundary(len) {
                len -= 1;
            }
            &text[..len]
        };
        let mut low = 0;
        let mut high = text.len();
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if quote(prefix(mid), true).len() <= room {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let excerpt = prefix(low);
        let excerpt = (!excerpt.is_empty()).then(|| quote(excerpt, true));
        // Only a source buffer has file line numbers; rendered rows do not.
        let reference = self.document.path().and_then(|path| {
            let path = path
                .to_str()
                .filter(|path| !path.chars().any(char::is_control))?;
            let last = self.document.line_of(range.end - 1) + 1;
            let reference = format!("File: {path}:{line}-{last}\n");
            (reference.len() <= room).then_some(reference)
        });
        if excerpt.is_none() && reference.is_none() {
            self.message = "No room for an annotation; shorten the draft first".into();
        } else {
            self.agent_choice = Some(AgentChoice::Annotation {
                destination,
                excerpt,
                reference,
                unsaved: self.document.is_dirty(),
            });
        }
        None
    }

    fn apply_annotation(&mut self, destination: Destination, quote: String) -> Option<Effect> {
        match destination {
            Destination::Pi { generation } => {
                self.append_pi_annotation(generation, &quote);
                None
            }
            Destination::Nest { id, fork } => self.apply_nest_annotation(id, fork, quote),
        }
    }
}
