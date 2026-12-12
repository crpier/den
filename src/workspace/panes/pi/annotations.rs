//! A source annotation is the original fenced Markdown plus a display label.
//! Peek/edit never reads its source file or routes a key to Pi.
use std::{ops::Range, sync::Arc};

use crate::{
    document::{RichPart, RichSpan, RichText},
    editing::{Command, Input, Mode},
    workspace::{
        DocumentId, Effect, PaneArea, PaneId, PromptView, SearchResponse, Workspace,
        modal_target::{EditSession, ModalTarget, is_read_only_text_command},
        pi::MAX_DRAFT_BYTES,
    },
};

use super::State;

pub(super) struct AnnotationOverlay {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    range: Range<usize>,
    label: Arc<str>,
    header: Option<String>,
    editing: bool,
    editor: ModalTarget,
}

pub(crate) struct AnnotationEditorView<'a> {
    pub(crate) buffer: &'a ModalTarget,
    pub(crate) message: &'a str,
    pub(crate) prompt: Option<PromptView<'a>>,
}

/// The producer wraps selections with a tilde fence. Keep the header intact
/// and regenerate a safe fence when edited text includes a longer tilde run.
fn fenced_parts(text: &str) -> Option<(&str, &str, &str)> {
    let (header, block) = text.split_once("\n\n")?;
    let source = header.strip_prefix("Annotation from ")?.strip_suffix(':')?;
    let (fence, rest) = block.split_once('\n')?;
    if fence.len() < 3 || !fence.bytes().all(|byte| byte == b'~') {
        return None;
    }
    let body = rest.strip_suffix(fence)?.strip_suffix('\n')?;
    Some((source, header, body))
}

fn annotated(
    text: String,
    prefix: usize,
    suffix: usize,
    label: Arc<str>,
) -> Result<RichText, &'static str> {
    let end = text.len() - suffix;
    RichText::new(
        text,
        vec![RichSpan {
            range: prefix..end,
            part: RichPart::Annotation { label },
        }],
    )
}

impl Workspace {
    pub(in crate::workspace::panes) fn append_pi_annotation(
        &mut self,
        generation: u64,
        quote: &str,
    ) {
        if self.pi.generation != generation
            || matches!(
                self.pi.state,
                State::Disconnected | State::Closing | State::Switching
            )
        {
            self.message = "Pi session changed; annotation canceled".into();
            return;
        }
        let len = self.pi_draft_value().text().len();
        let separator = if len == 0 { "" } else { "\n\n" };
        if len + separator.len() + quote.len() > MAX_DRAFT_BYTES {
            self.message = "Annotation does not fit the Pi draft".into();
            return;
        }
        let text = format!("{separator}{quote}");
        // The size-limit choice can insert a plain file/lines reference instead
        // of a quote. That is intentionally not an expandable annotation.
        let quote_body = quote.strip_suffix('\n').unwrap_or(quote);
        let content = match fenced_parts(quote_body) {
            Some((source, _, _)) => annotated(
                text,
                separator.len(),
                quote.len() - quote_body.len(),
                source.into(),
            ),
            None => Ok(RichText::plain(text)),
        };
        let content = match content {
            Ok(content) => content,
            Err(error) => {
                self.message = error.into();
                return;
            }
        };
        let id = self.pi_draft_buffer();
        let Some(document) = self.document_by_id_mut(id) else {
            return;
        };
        let end = len + content.text().len();
        if let Err(error) = document.replace_rich(len..len, content, len, end) {
            self.message = error.into();
            return;
        }
        self.take_selection();
        self.message = "Annotation added to the Pi draft; nothing sent".into();
    }

    pub(in crate::workspace) fn peek_pi_annotation(&mut self) -> bool {
        let Some(span) = self.document.annotation_on_line(self.cursor_line()) else {
            return false;
        };
        let RichPart::Annotation { label } = &span.part else {
            return false;
        };
        let text = self.document.slice(span.range.clone());
        let (header, body) = fenced_parts(&text)
            .map_or((None, text.as_str()), |(_, header, body)| {
                (Some(header.to_owned()), body)
            });
        let mut editor = ModalTarget::new(body, None);
        editor.wrap_prose();
        self.pi.annotation = Some(Box::new(AnnotationOverlay {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
            range: span.range.clone(),
            label: label.clone(),
            header,
            editing: false,
            editor,
        }));
        true
    }

    pub(in crate::workspace) fn pi_annotation_open(&self) -> bool {
        self.pi.annotation.is_some()
    }

    pub(crate) fn pi_annotation_overlay(&self) -> Option<(&str, bool, &ModalTarget)> {
        let overlay = self.pi.annotation.as_deref()?;
        Some((&overlay.label, overlay.editing, &overlay.editor))
    }

    pub(crate) fn prepare_pi_annotation(
        &mut self,
        area: PaneArea,
    ) -> Option<AnnotationEditorView<'_>> {
        let overlay = self.pi.annotation.as_deref_mut()?;
        overlay.editor.resize(area);
        Some(AnnotationEditorView {
            buffer: &overlay.editor,
            message: &overlay.editor.message,
            prompt: overlay.editor.prompt(),
        })
    }

    pub(in crate::workspace) fn pi_annotation_input(&mut self, input: Input) -> Option<Effect> {
        let mut overlay = self.pi.annotation.take()?;
        if overlay.pane != self.active_pane()
            || overlay.document != self.active_document_id()
            || overlay.revision != self.document.revision()
        {
            self.message = "Draft changed; annotation view closed".into();
            return None;
        }
        let idle_peek = !overlay.editing
            && overlay.editor.modal.is_idle_normal()
            && overlay.editor.prompt.is_none()
            && !overlay.editor.search_submission_pending()
            && overlay.editor.direct_search_feedback().is_none();
        match input {
            Input::Control('c') => return None,
            Input::Char('K') if idle_peek => overlay.editing = true,
            Input::Escape if idle_peek => return None,
            Input::Escape
                if overlay.editing
                    && overlay.editor.modal.mode() == Mode::Normal
                    && !overlay.editor.modal.rejecting_insert()
                    && !overlay.editor.modal.awaits_motion_or_replacement()
                    && overlay.editor.modal.pending_keys().is_empty()
                    && overlay.editor.prompt.is_none()
                    && !overlay.editor.search_submission_pending() =>
            {
                if !overlay.editor.document.is_dirty() || self.commit_pi_annotation(&mut overlay) {
                    return None;
                }
            }
            Input::Control('g' | '\r') => {}
            Input::Control('y') if overlay.editing || overlay.editor.prompt.is_none() => {}
            _ => {
                let mut session = EditSession::new(
                    &mut self.registers,
                    &mut self.macro_slots,
                    &mut self.usage.delta,
                );
                let effect = if overlay.editing {
                    overlay.editor.handle_field(input, &mut session)
                } else {
                    handle_peek_input(&mut overlay.editor, input, &mut session)
                };
                self.pi.annotation = Some(overlay);
                return effect;
            }
        }
        self.pi.annotation = Some(overlay);
        None
    }

    pub(in crate::workspace) fn finish_pi_annotation_search(
        &mut self,
        response: SearchResponse,
    ) -> bool {
        let Some(overlay) = self.pi.annotation.as_deref_mut() else {
            return false;
        };
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        overlay.editor.finish_local_search(response, &mut session)
    }

    fn commit_pi_annotation(&mut self, overlay: &mut AnnotationOverlay) -> bool {
        let body = overlay.editor.document.snapshot().to_string();
        let header = overlay
            .header
            .clone()
            .unwrap_or_else(|| format!("Annotation from {}:", overlay.label));
        let fence = tilde_fence(&body);
        let text = format!("{header}\n\n{fence}\n{body}\n{fence}");
        let range = overlay.range.clone();
        if self.document.len() - range.len() + text.len() > MAX_DRAFT_BYTES {
            overlay.editor.message =
                "Quote exceeds draft limit · shorten or Ctrl-c discard edit".into();
            return false;
        }
        let content = match annotated(text, 0, 0, overlay.label.clone()) {
            Ok(content) => content,
            Err(error) => {
                overlay.editor.message = error.into();
                return false;
            }
        };
        let start = range.start;
        if !self
            .editor()
            .apply_rich_edits(vec![(range, content)], start)
        {
            overlay.editor.message = std::mem::take(&mut self.message);
            return false;
        }
        self.prepare_active_viewport();
        true
    }
}

fn handle_peek_input(
    editor: &mut ModalTarget,
    input: Input,
    session: &mut EditSession<'_>,
) -> Option<Effect> {
    if editor.discard_rejected_insert_input(&input) || editor.handle_pending_search(&input, session)
    {
        return None;
    }
    editor.message.clear();
    if editor.prompt.is_some() {
        return editor.handle_search_prompt(input, session);
    }
    if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
        editor.cancel_search();
    }
    let command = editor.editing_command(input, session)?;
    if is_read_only_text_command(&command) {
        return editor.execute(command, session);
    }

    let mut uncounted = &command;
    while let Command::Counted { command, .. } = uncounted {
        uncounted = command;
    }
    if uncounted.enters_insert() {
        // Swallow the intended insert body, including a literal K, until Esc.
        editor.modal.reject_insert_body();
        editor.message = "Read-only · Esc to resume".into();
    } else {
        editor.message = "Read-only · K to edit".into();
    }
    None
}

pub(in crate::workspace::panes) fn tilde_fence(text: &str) -> String {
    "~".repeat(3.max(1 + text.split(|c| c != '~').map(str::len).max().unwrap_or(0)))
}
