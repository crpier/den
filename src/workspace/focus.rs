//! Input precedence, derived from the state that each handler already owns.
use super::{Effect, Mode, PromptView, Workspace};
use crate::editing::InsertRejection;

pub(super) enum Routing {
    PassThrough,
    Handled,
    Effect(Effect),
}

impl Routing {
    pub(super) fn handled(effect: Option<Effect>) -> Self {
        effect.map_or(Self::Handled, Self::Effect)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputOwner {
    GitStage,
    RejectedInsert,
    DirectSearch,
    BranchSwitch,
    ExplorerApply,
    ExplorationDialog,
    CommandOpen,
    DiffLoad,
    ExplorerReview,
    Terminal,
    AgentChoice,
    PiQuestion,
    PiAnnotation,
    PiImagePreview,
    Close,
    DiskComparison,
    Refactor,
    Spell,
    Preview,
    PickerOpen,
    Report,
    Prompt,
    Picker,
    Quickfix,
    PiQueue,
    Diff,
    History,
    // Explorer and terminal inspection share the modal parser, not the editor's
    // background navigation and editing eligibility.
    Explorer,
    TerminalInspect,
    Editor,
}

impl InputOwner {
    pub(crate) fn uses_window_modal(self) -> bool {
        matches!(
            self,
            Self::Editor | Self::Explorer | Self::TerminalInspect | Self::Diff
        )
    }
}

pub(crate) struct FocusedInput<'a> {
    pub owner: InputOwner,
    // Generated text delegates to an independent target and search prompt.
    pub detached: bool,
    pub prompt_prefix: Option<char>,
    pub mode: Mode,
    pub pending_keys: &'a str,
    pub awaits_motion_or_replacement: bool,
    pub insert_rejection: Option<InsertRejection>,
    pub recording_macro: Option<char>,
}

impl<'a> FocusedInput<'a> {
    fn new(owner: InputOwner) -> Self {
        Self {
            owner,
            detached: false,
            prompt_prefix: None,
            mode: Mode::Normal,
            pending_keys: "",
            awaits_motion_or_replacement: false,
            insert_rejection: None,
            recording_macro: None,
        }
    }

    fn show_prompt(&mut self, prompt: PromptView<'a>) {
        self.mode = prompt.mode;
        self.pending_keys = prompt.pending_keys;
        self.awaits_motion_or_replacement = prompt.awaits_motion_or_replacement;
        self.insert_rejection = prompt.insert_rejection;
        self.recording_macro = prompt.recording_macro;
    }

    pub fn uses_window_modal(&self) -> bool {
        !self.detached && self.owner.uses_window_modal()
    }
}

impl Workspace {
    pub(crate) fn input_owner(&self) -> InputOwner {
        use InputOwner::*;
        // Order is significant: Keymaps can cover a prompt, but an ordinary
        // picker cannot take input from the prompt.
        if self.reviewing_git_stage() {
            GitStage
        } else if self.modal.rejecting_insert() {
            RejectedInsert
        } else if self.direct_search_feedback().is_some() {
            DirectSearch
        } else if self.switching_branch {
            BranchSwitch
        } else if self.explorer_is_applying() {
            ExplorerApply
        } else if self.exploration_dialog().is_some() {
            ExplorationDialog
        } else if self.command_opening() {
            CommandOpen
        } else if self.diff_tree_loading() {
            DiffLoad
        } else if self.explorer_review().is_some() {
            ExplorerReview
        } else if self.terminal_input_mode() {
            Terminal
        } else if self.pi_reply_has_focus() {
            PiQuestion
        } else if self.pi_annotation_open() {
            PiAnnotation
        } else if self.agent_choice.is_some() {
            AgentChoice
        } else if self.confirming_buffer_close() {
            Close
        } else if self.disk_comparison().is_some() || self.comparison_pending() {
            DiskComparison
        } else if self.has_refactor_input() {
            Refactor
        } else if self.spell_menu().is_some() {
            Spell
        } else if self.preview().is_some_and(|preview| preview.cursor.focused) {
            Preview
        } else if self.picker_opening() {
            PickerOpen
        } else if self.active_report().is_some() {
            Report
        } else if self.prompt.is_some()
            && !self.picker.as_ref().is_some_and(super::Picker::is_keymaps)
        {
            Prompt
        } else if self.picker.is_some() {
            Picker
        } else if self.quickfix_focused() {
            Quickfix
        } else if self.pi_queue_focused() {
            PiQueue
        } else if self.diff_tool_focus() {
            Diff
        } else if self.history_selection.is_some() {
            History
        } else if self.is_terminal_buffer(self.active_document_id()) {
            TerminalInspect
        } else if self.is_explorer(self.active_document_id()) {
            Explorer
        } else if self.pi_image_preview().is_some() {
            PiImagePreview
        } else {
            Editor
        }
    }

    pub(crate) fn detached_text(&self) -> Option<&super::modal_target::ModalTarget> {
        self.quickfix_buffer()
            .or_else(|| self.pi_queue_buffer())
            .or_else(|| self.diff_text())
    }

    pub(crate) fn focused_input(&self) -> FocusedInput<'_> {
        use InputOwner::*;
        let owner = self.input_owner();
        let generated = match owner {
            Quickfix => self.quickfix_buffer(),
            PiQueue => self.pi_queue_buffer(),
            Diff | Preview => self.diff_text(),
            _ => None,
        };
        if let Some(buffer) = generated {
            let mut input = FocusedInput::new(if buffer.modal.rejecting_insert() {
                RejectedInsert
            } else if buffer.direct_search_feedback().is_some() {
                DirectSearch
            } else if buffer.prompt.is_some() {
                Prompt
            } else {
                if owner == Quickfix { Editor } else { owner }
            });
            input.detached = true;
            if let Some(prompt) = buffer.prompt() {
                input.prompt_prefix = Some(buffer.modal.prompt_prefix());
                input.show_prompt(prompt);
                if buffer.search_submission_pending() {
                    input.pending_keys = "";
                    input.awaits_motion_or_replacement = false;
                }
            } else {
                input.mode = buffer.modal.mode();
                input.insert_rejection = buffer.modal.insert_rejection;
                if !buffer.modal.rejecting_insert() {
                    input.pending_keys = buffer.modal.pending_keys();
                    input.awaits_motion_or_replacement =
                        buffer.modal.awaits_motion_or_replacement();
                }
                input.recording_macro = buffer.recording_macro();
            }
            return input;
        }
        let mut input = FocusedInput::new(owner);
        if owner == PiQuestion {
            let (prompt, editor) = self.pi_question_focus();
            if let Some(prompt) = prompt {
                input.show_prompt(prompt);
            } else if let Some(editor) = editor {
                input.mode = editor.modal.mode();
                input.pending_keys = editor.modal.pending_keys();
                input.insert_rejection = editor.modal.insert_rejection;
                input.recording_macro = editor.recording_macro();
            }
            return input;
        }
        if owner == PiAnnotation {
            if let Some((_, true, editor)) = self.pi_annotation_overlay() {
                if let Some(prompt) = editor.prompt() {
                    input.show_prompt(prompt);
                } else {
                    input.mode = editor.modal.mode();
                    input.pending_keys = editor.modal.pending_keys();
                    input.awaits_motion_or_replacement =
                        editor.modal.awaits_motion_or_replacement();
                    input.insert_rejection = editor.modal.insert_rejection;
                    input.recording_macro = editor.recording_macro();
                }
            }
            return input;
        }
        let prompt = match owner {
            ExplorationDialog => self
                .exploration_dialog()
                .and_then(|dialog| dialog.input())
                .inspect(|_| input.prompt_prefix = Some('>')),
            Refactor => self
                .refactor_prompt()
                .inspect(|_| input.prompt_prefix = Some('R')),
            Picker | PickerOpen => self.picker().map(super::Picker::query_view),
            Prompt => {
                let prefix = self.modal.prompt_prefix();
                input.prompt_prefix = Some(prefix);
                self.prompt.as_ref().map(|prompt| prompt.view(prefix))
            }
            _ => None,
        };
        if let Some(prompt) = prompt {
            input.show_prompt(prompt);
            if owner == PickerOpen
                || owner == Prompt
                    && (self.search_submission_pending()
                        || self.substitution_submission_pending()
                        || self.reviewing_substitution())
            {
                input.pending_keys = "";
                input.awaits_motion_or_replacement = false;
            }
        } else if matches!(
            owner,
            Editor | Explorer | TerminalInspect | Diff | RejectedInsert
        ) {
            input.mode = self.modal.mode();
            input.insert_rejection = self.modal.insert_rejection;
            if owner != RejectedInsert {
                input.pending_keys = self.modal.pending_keys();
                input.awaits_motion_or_replacement = self.modal.awaits_motion_or_replacement();
            }
            if matches!(owner, Editor | Explorer | TerminalInspect | RejectedInsert) {
                input.recording_macro = self.recording_macro();
            }
        }
        input
    }

    /// Guard operations on the source target, not on a modal tool window.
    /// A passive preview still permits typing but must not be displaced by a
    /// background lookup, formatter or refactor.
    pub(super) fn editor_navigation_focused(&self) -> bool {
        self.modal.mode() == Mode::Normal
            && self.input_owner() == InputOwner::Editor
            && self.preview().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Document, editing::Input, workspace::SearchWorker};

    #[test]
    fn keymaps_owns_keys_over_a_search_without_landing_its_late_preview() {
        let mut workspace = Workspace::new(Document::from_text("hello\nworld\n"));
        workspace.layout_panes(80, 14);
        workspace.handle(Input::Char('/'));
        let Some(Effect::Search(scan)) = workspace.handle(Input::Paste("wor".into())) else {
            panic!("expected a search preview scan");
        };
        assert_eq!(workspace.focused_input().mode, Mode::Insert);
        for input in [Input::Escape, Input::Char('s'), Input::Char('k')] {
            workspace.handle(input);
        }
        workspace.handle(Input::Paste("find".into()));
        assert_eq!(workspace.focused_input().mode, Mode::Insert);
        assert_eq!(workspace.picker().unwrap().query(), "find");
        let mut worker = SearchWorker::default();
        workspace.finish_search(worker.run(scan));
        assert_eq!(workspace.cursor_line(), 0);
        workspace.handle(Input::Escape);
        workspace.handle(Input::Char('d'));
        let input = workspace.focused_input();
        assert_eq!(input.mode, Mode::Normal);
        assert_eq!(input.pending_keys, "d");
        assert!(input.awaits_motion_or_replacement);
        workspace.handle(Input::Control('c'));
        let input = workspace.focused_input();
        assert_eq!(input.prompt_prefix, Some('/'));
        assert_eq!(input.mode, Mode::Normal);
        assert!(input.pending_keys.is_empty());
        assert_eq!(workspace.prompt().unwrap().text, "wor");
        let Some(Effect::Search(scan)) = workspace.handle(Input::Enter) else {
            panic!("expected a submitted search scan");
        };
        workspace.finish_search(worker.run(scan));
        assert_eq!(workspace.cursor_line(), 1);
        assert!(matches!(workspace.input_owner(), InputOwner::Editor));
    }
}
