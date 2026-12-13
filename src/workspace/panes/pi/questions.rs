//! A question belongs to the attached Pi generation, not to the underlying editor.
use std::collections::BTreeMap;

use crate::{
    editing::{Input, Mode},
    workspace::{
        Effect, InputOwner, PaneArea, PiAnswer, PiNoticeLevel, PiQuestion, PiQuestionKind, PiReply,
        PiRequest, PromptView, Workspace,
        modal_target::{EditSession, ModalTarget},
        pi::interaction::MAX_ANSWER_BYTES,
        prompt::PromptEditor,
        search::SearchResponse,
    },
};

const MAX_STATUS_ENTRIES: usize = 32;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Interaction {
    pending: Option<Pending>,
    statuses: BTreeMap<String, String>,
    pub(super) retry: Option<String>,
    notice: Option<(PiNoticeLevel, String)>,
    compaction_toast: Option<String>,
}

struct Pending {
    question: PiQuestion,
    presentation: Option<Presentation>,
    sent: bool,
    notified: bool,
}

enum Presentation {
    Select,
    Confirm { first_row: usize, last_start: usize },
    Input(Box<PromptEditor>),
    Editor(Box<ModalTarget>),
}

pub(crate) enum PiQuestionView<'a> {
    Confirm {
        title: &'a str,
        message: &'a str,
        first_row: usize,
    },
    Input {
        title: &'a str,
        placeholder: &'a str,
        prompt: PromptView<'a>,
        message: &'a str,
    },
    Editor {
        title: &'a str,
    },
}

pub(crate) struct PiQuestionEditor<'a> {
    pub(crate) buffer: &'a ModalTarget,
    pub(crate) message: &'a str,
    pub(crate) prompt: Option<PromptView<'a>>,
}

impl Interaction {
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn set_status(&mut self, key: String, text: Option<String>) {
        if let Some(text) = text {
            if self.statuses.len() < MAX_STATUS_ENTRIES || self.statuses.contains_key(&key) {
                self.statuses.insert(key, text);
            }
        } else {
            self.statuses.remove(&key);
        }
    }
}

impl Workspace {
    pub(super) fn receive_pi_question(&mut self, question: PiQuestion) {
        self.pi.interaction.pending = Some(Pending {
            question,
            presentation: None,
            sent: false,
            notified: false,
        });
        // Never interrupt a text edit, a pending operator/prefix, a macro, or
        // another overlay. Explicit Space Space q also works from another tab.
        if self.is_pi_tab()
            && (self.document.is_pi() || self.document.is_pi_draft())
            && self.editor_navigation_focused()
            && self.modal.pending_keys().is_empty()
            && !self.modal.awaits_motion_or_replacement()
            && self.recording_macro().is_none()
        {
            self.show_pi_question();
        }
    }

    pub(super) fn show_pi_question(&mut self) {
        if self.modal.mode() != Mode::Normal
            || !matches!(
                self.input_owner(),
                InputOwner::Editor | InputOwner::Explorer | InputOwner::TerminalInspect
            )
        {
            return;
        }
        let Some(pending) = &mut self.pi.interaction.pending else {
            self.message = "Pi has no pending question".into();
            return;
        };
        if pending.sent || pending.presentation.is_some() {
            return;
        }
        // An overlay leaves the original tab, window, cursor, scroll and edit
        // history alone. A multiline reply is its own temporary edit target.
        pending.presentation = Some(match &pending.question.kind {
            PiQuestionKind::Select(options) => {
                self.picker = Some(crate::workspace::Picker::pi_question(
                    &pending.question.title,
                    options,
                ));
                Presentation::Select
            }
            PiQuestionKind::Confirm { .. } => Presentation::Confirm {
                first_row: 0,
                last_start: 0,
            },
            PiQuestionKind::Input { .. } => {
                Presentation::Input(Box::new(PromptEditor::new("", MAX_ANSWER_BYTES)))
            }
            PiQuestionKind::Editor { prefill } => {
                let mut editor = ModalTarget::new(prefill, None);
                editor.start_insert();
                Presentation::Editor(Box::new(editor))
            }
        });
    }

    pub(super) fn close_pi_question(&mut self, sequence: u64, timed_out: bool) {
        if self
            .pi
            .interaction
            .pending
            .as_ref()
            .is_some_and(|pending| pending.question.sequence == sequence)
        {
            self.clear_pi_question();
            if timed_out {
                self.pi_feedback(PiNoticeLevel::Warning, "Question timed out".into());
            }
        }
    }

    pub(super) fn clear_pi_question(&mut self) {
        self.pi.interaction.pending = None;
        if self
            .picker
            .as_ref()
            .is_some_and(crate::workspace::Picker::is_pi_question)
        {
            self.picker = None;
        }
    }

    pub(super) fn pi_reply_dispatch_failed(&mut self, reply: PiReply) {
        if let Some(pending) = &mut self.pi.interaction.pending
            && reply.generation == self.pi.generation
            && reply.sequence == pending.question.sequence
        {
            pending.sent = false;
            if let PiQuestionKind::Select(options) = &pending.question.kind
                && pending.presentation.is_some()
            {
                self.picker = Some(crate::workspace::Picker::pi_question(
                    &pending.question.title,
                    options,
                ));
            }
            if matches!(pending.presentation, Some(Presentation::Confirm { .. })) {
                // The retry must be redrawn and armed before another answer.
                self.renew_confirmation();
            }
            self.message = "Pi input is busy; try answering again".into();
        }
    }

    pub(in crate::workspace) fn accept_pi_choice(&mut self, index: usize) -> Option<Effect> {
        self.send_pi_answer(PiAnswer::Choice(index))
    }

    pub(in crate::workspace) fn cancel_pi_choice(&mut self) -> Option<Effect> {
        self.send_pi_answer(PiAnswer::Cancelled)
    }

    fn send_pi_answer(&mut self, answer: PiAnswer) -> Option<Effect> {
        let pending = self.pi.interaction.pending.as_mut()?;
        if pending.sent || pending.presentation.is_none() {
            return None;
        }
        pending.sent = true;
        Some(Effect::Pi(PiRequest::Reply(PiReply {
            generation: self.pi.generation,
            sequence: pending.question.sequence,
            answer,
        })))
    }

    fn pi_presentation(&self) -> Option<&Presentation> {
        let pending = self
            .pi
            .interaction
            .pending
            .as_ref()
            .filter(|pending| !pending.sent)?;
        pending.presentation.as_ref()
    }

    /// The frontend fences queued keystrokes whenever this input owner changes.
    pub fn pi_question_input_sequence(&self) -> Option<u64> {
        self.pi_presentation()?;
        Some(self.pi.interaction.pending.as_ref()?.question.sequence)
    }

    pub(in crate::workspace) fn pi_confirmation_identity(&self) -> Option<(u64, u64)> {
        let pending = self.pi.interaction.pending.as_ref()?;
        (!pending.sent && matches!(pending.presentation, Some(Presentation::Confirm { .. })))
            .then_some((self.pi.generation, pending.question.sequence))
    }

    pub(in crate::workspace) fn pi_reply_has_focus(&self) -> bool {
        matches!(
            self.pi_presentation(),
            Some(Presentation::Confirm { .. } | Presentation::Input(_) | Presentation::Editor(_))
        )
    }

    pub(in crate::workspace) fn pi_question_focus(
        &self,
    ) -> (Option<PromptView<'_>>, Option<&ModalTarget>) {
        match self.pi_presentation() {
            Some(Presentation::Input(editor)) => (Some(editor.view('>')), None),
            Some(Presentation::Editor(editor)) => (editor.prompt(), Some(editor)),
            _ => (None, None),
        }
    }

    pub(crate) fn pi_question_view(&self) -> Option<PiQuestionView<'_>> {
        let presentation = self.pi_presentation()?;
        let question = &self.pi.interaction.pending.as_ref()?.question;
        let title = question.title.as_str();
        match (presentation, &question.kind) {
            (Presentation::Confirm { first_row, .. }, PiQuestionKind::Confirm { message }) => {
                Some(PiQuestionView::Confirm {
                    title,
                    message,
                    first_row: *first_row,
                })
            }
            (Presentation::Input(editor), PiQuestionKind::Input { placeholder }) => {
                Some(PiQuestionView::Input {
                    title,
                    placeholder,
                    prompt: editor.view('>'),
                    message: &editor.editor.message,
                })
            }
            (Presentation::Editor(_), PiQuestionKind::Editor { .. }) => {
                Some(PiQuestionView::Editor { title })
            }
            _ => None,
        }
    }

    pub(crate) fn layout_pi_confirmation(&mut self, max_scroll: usize) {
        if let Some(Presentation::Confirm {
            first_row,
            last_start,
        }) = self
            .pi
            .interaction
            .pending
            .as_mut()
            .and_then(|pending| pending.presentation.as_mut())
        {
            *last_start = max_scroll;
            *first_row = (*first_row).min(max_scroll);
        }
    }

    pub(crate) fn prepare_pi_question_editor(
        &mut self,
        area: PaneArea,
    ) -> Option<PiQuestionEditor<'_>> {
        let pending = self
            .pi
            .interaction
            .pending
            .as_mut()
            .filter(|pending| !pending.sent)?;
        let Presentation::Editor(editor) = pending.presentation.as_mut()? else {
            return None;
        };
        editor.resize(area);
        Some(PiQuestionEditor {
            buffer: editor,
            message: &editor.message,
            prompt: editor.prompt(),
        })
    }

    pub(in crate::workspace) fn pi_question_input(&mut self, input: Input) -> Option<Effect> {
        let presentation = self
            .pi
            .interaction
            .pending
            .as_mut()?
            .presentation
            .as_mut()?;
        if input == Input::Control('c') {
            return self.send_pi_answer(PiAnswer::Cancelled);
        }
        let answer = match presentation {
            Presentation::Select => return None, // Routed by the picker.
            Presentation::Confirm {
                first_row,
                last_start,
            } => match input {
                Input::Down | Input::Char('j') => {
                    *first_row = (*first_row + 1).min(*last_start);
                    return None;
                }
                Input::Up | Input::Char('k') => {
                    *first_row = first_row.saturating_sub(1);
                    return None;
                }
                Input::Char(key @ ('y' | 'Y' | 'n' | 'N'))
                    if self.confirmation_choices_visible() =>
                {
                    PiAnswer::Confirmed(matches!(key, 'y' | 'Y'))
                }
                Input::Escape => PiAnswer::Cancelled,
                _ => return None, // No implicit default on Enter.
            },
            Presentation::Input(editor) => {
                let mut session = EditSession::new(
                    &mut self.registers,
                    &mut self.macro_slots,
                    &mut self.usage.delta,
                );
                if editor.dismisses(&input) && editor.editor.prompt.is_none() {
                    PiAnswer::Cancelled
                } else if input == Input::Enter
                    && editor.editor.prompt.is_none()
                    && !editor.editor.modal.rejecting_insert()
                {
                    editor.finish_expanding_insert(&mut session).ok()?;
                    PiAnswer::Text(editor.text().to_owned())
                } else {
                    return editor.handle(input, &mut session).0;
                }
            }
            Presentation::Editor(editor) => {
                let mut session = EditSession::new(
                    &mut self.registers,
                    &mut self.macro_slots,
                    &mut self.usage.delta,
                );
                if input == Input::Escape
                    && editor.modal.mode() == Mode::Normal
                    && editor.modal.pending_keys().is_empty()
                    && editor.prompt.is_none()
                {
                    PiAnswer::Cancelled
                } else if matches!(input, Input::Control('y' | '\r'))
                    && editor.prompt.is_none()
                    && !editor.modal.rejecting_insert()
                {
                    let mut editor = editor.editor(&mut session);
                    // Finish any text-changing tail now. Leave ordinary edits
                    // alone so a refused reply stays ready for typing.
                    if editor.insert_will_expand() {
                        editor.finish_submission_edit().ok()?;
                    }
                    if editor.document.len() > MAX_ANSWER_BYTES {
                        *editor.message =
                            "Pi reply exceeds 64 KiB; shorten it before sending".into();
                        return None;
                    }
                    PiAnswer::Text(editor.document.snapshot().to_string())
                } else {
                    return editor.handle_field(input, &mut session);
                }
            }
        };
        self.send_pi_answer(answer)
    }

    pub(in crate::workspace) fn finish_pi_question_search(
        &mut self,
        response: SearchResponse,
    ) -> bool {
        let Some(presentation) = self
            .pi
            .interaction
            .pending
            .as_mut()
            .and_then(|pending| pending.presentation.as_mut())
        else {
            return false;
        };
        let editor = match presentation {
            Presentation::Input(input) => input.editor.as_mut(),
            Presentation::Editor(editor) => editor.as_mut(),
            _ => return false,
        };
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        editor.finish_local_search(response, &mut session)
    }

    pub(super) fn pi_feedback(&mut self, level: PiNoticeLevel, message: String) {
        self.record_pi_feedback(level, &message);
        self.pi.interaction.notice = Some((level, message));
    }

    pub(super) fn pi_compaction_feedback(&mut self, level: PiNoticeLevel, message: String) {
        if self.is_pi_tab() {
            self.pi.interaction.compaction_toast = Some(message.clone());
        }
        self.pi_feedback(level, message);
    }

    pub(crate) fn take_pi_compaction_toast(&mut self) -> Option<String> {
        let toast = self.pi.interaction.compaction_toast.take();
        toast.filter(|_| self.is_pi_tab())
    }

    pub(super) fn record_pi_feedback(&mut self, level: PiNoticeLevel, message: &str) {
        let prefix = match level {
            PiNoticeLevel::Info => "Pi",
            PiNoticeLevel::Warning => "Pi warning",
            PiNoticeLevel::Error => "Pi error",
        };
        self.usage
            .remember_feedback(&format!("{prefix}: {message}"));
    }

    pub(in crate::workspace) fn dismiss_pi_notice(&mut self) {
        if self.is_pi_tab() {
            self.pi.interaction.notice = None;
        }
    }

    pub(crate) fn pi_status_entries(&self) -> impl Iterator<Item = (PiNoticeLevel, &str)> {
        let interaction = &self.pi.interaction;
        let question = interaction.pending.as_ref().map(|pending| {
            if pending.sent {
                "Sending answer…"
            } else {
                "Space Space q · Answer Pi"
            }
        });
        self.is_pi_tab()
            .then_some(())
            .into_iter()
            .flat_map(move |()| {
                question
                    .into_iter()
                    .map(|text| (PiNoticeLevel::Warning, text))
                    .chain(
                        interaction
                            .retry
                            .iter()
                            .map(|text| (PiNoticeLevel::Warning, text.as_str())),
                    )
                    .chain(
                        interaction
                            .notice
                            .iter()
                            .map(|(level, text)| (*level, text.as_str())),
                    )
                    .chain(
                        interaction
                            .statuses
                            .values()
                            .map(|text| (PiNoticeLevel::Info, text.as_str())),
                    )
            })
    }

    pub(crate) fn take_pi_question_toast(&mut self) -> Option<(u64, u64)> {
        if self.is_pi_tab() {
            return None;
        }
        let pending = self.pi.interaction.pending.as_mut()?;
        if pending.notified || pending.sent || pending.presentation.is_some() {
            return None;
        }
        pending.notified = true;
        Some((self.pi.generation, pending.question.sequence))
    }

    pub(crate) fn pi_question_toast_is_current(&self, generation: u64, sequence: u64) -> bool {
        !self.is_pi_tab()
            && self.pi.generation == generation
            && self.pi.interaction.pending.as_ref().is_some_and(|pending| {
                !pending.sent
                    && pending.presentation.is_none()
                    && pending.question.sequence == sequence
            })
    }
}
