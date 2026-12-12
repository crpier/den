//! Diff-specific keys dispatch view actions. Ordinary text commands always
//! run on the focused generated buffer, never on a hidden working buffer.
use super::{Diffs, Effect, OpenIntent, PaneId, PatchText, Workspace, text};
use crate::{
    editing::{Command, Input, Mode, panes::PaneCommand},
    workspace::{
        PreviewContent, Routing, SearchWorker,
        modal_target::{ClipboardEdit, EditSession, ModalTarget, is_read_only_text_command},
    },
};

impl super::super::Panes {
    pub(in crate::workspace) fn diff_target_mut(
        &mut self,
        pane: PaneId,
    ) -> Option<&mut ModalTarget> {
        self.diffs.target_mut(pane)
    }
}

impl Diffs {
    fn target_mut(&mut self, pane: PaneId) -> Option<&mut ModalTarget> {
        let viewer = self.items.get_mut(&pane)?;
        if viewer.tree_focus {
            Some(&mut viewer.tree)
        } else {
            viewer.snapshot.as_mut().map(|patch| &mut patch.buffer)
        }
    }
}

impl Workspace {
    pub(crate) fn diff_text(&self) -> Option<&ModalTarget> {
        if let Some(reader) = self
            .preview()
            .and_then(|preview| preview.comparison.as_ref())
        {
            return Some(&reader.buffer);
        }
        let viewer = self.diff_viewer(self.active_pane())?;
        if self.quickfix_focused() {
            None
        } else if viewer.tree_focus {
            Some(&viewer.tree)
        } else {
            viewer.snapshot.as_ref().map(|patch| &patch.buffer)
        }
    }

    pub(crate) fn diff_text_mut(&mut self) -> Option<&mut ModalTarget> {
        if self.quickfix_focused() {
            return None;
        }
        let pane = self.active_pane();
        if self.comparison_hunk_focused() {
            return Some(&mut self.preview.as_mut()?.comparison.as_mut()?.buffer);
        }
        self.diff_viewer(pane)?;
        self.panes.diffs.target_mut(pane)
    }

    fn diff_edit_session(&mut self) -> Option<(&mut ModalTarget, EditSession<'_>)> {
        let pane = self.active_pane();
        self.diff_text()?;
        let buffer = if self.comparison_hunk_focused() {
            &mut self.preview.as_mut()?.comparison.as_mut()?.buffer
        } else {
            self.panes.diffs.target_mut(pane)?
        };
        let session = EditSession {
            registers: &mut self.registers,
            macros: &mut self.macro_slots,
            usage: &mut self.usage.delta,
            clipboard: Some(ClipboardEdit {
                request: &mut self.clipboard_request,
                oversized: &mut self.oversized_copy,
                last_cut: &mut self.last_cut,
            }),
        };
        Some((buffer, session))
    }

    pub(super) fn execute_diff_text(&mut self, command: Command) -> Option<Effect> {
        let tree = self.diff_tree_focused();
        let hidden = tree && !self.diff_tree_visible();
        let (buffer, mut session) = self.diff_edit_session()?;
        let effect = if is_read_only_text_command(&command) {
            if hidden
                && !matches!(
                    command,
                    Command::OpenPrompt { .. } | Command::CancelSelection
                )
            {
                buffer.message = "Resize to see the Changes tree".into();
                None
            } else {
                buffer.execute(command, &mut session)
            }
        } else {
            if command.enters_insert() {
                buffer.modal.reject_insert_body();
            }
            buffer.message = if tree {
                "Changed-file tree is read-only"
            } else {
                "Comparison is read-only"
            }
            .into();
            None
        };
        self.message = self.diff_text()?.message.clone();
        self.finish_tree_text_search(effect)
    }

    fn finish_tree_text_search(&mut self, effect: Option<Effect>) -> Option<Effect> {
        match effect {
            Some(Effect::Search(request)) if self.diff_tree_focused() && request.small_exact() => {
                // Keep the immediate preview for small literal path queries,
                // using the same matcher and caret as other buffers.
                let reply = SearchWorker::default().run(request);
                self.finish_search(reply).map(Effect::Search)
            }
            effect => effect,
        }
    }

    pub(in crate::workspace) fn diff_key(&mut self, input: Input) -> Option<Effect> {
        let pane = self.active_pane();
        self.prepare_diff_text(pane, self.active_pane_area());
        self.completion = None;
        let reader = self.comparison_hunk_focused();
        let tree = self.diff_tree_focused();
        let tree_visible = self.diff_tree_visible();
        let buffer = self.diff_text()?;
        if reader && buffer.modal.mode() == Mode::Command {
            // Consume a refused Ex command as a unit. In particular its `q`
            // must not dismiss the reader and send the rest to the file.
            if matches!(input, Input::Enter | Input::Escape | Input::Control('c')) {
                let buffer = self.diff_text_mut()?;
                buffer.modal.dismiss_prompt();
                if let Some(selection) = buffer.view.selection {
                    buffer.modal.enter_visual(selection.kind);
                }
            }
            self.message = "Comparison is read-only".into();
            return None;
        }
        if buffer.modal.rejecting_insert()
            || buffer.prompt.is_some()
            || buffer.direct_search_feedback().is_some()
        {
            // Do not submit a hidden tree search or switch its literal mode.
            // Nested prompts still work as ordinary input editors.
            if tree
                && buffer.at_outer_search_prompt()
                && (input == Input::Control('t') || (!tree_visible && input == Input::Enter))
            {
                return None;
            }
            let (buffer, mut session) = self.diff_edit_session()?;
            buffer.message.clear();
            let effect = if buffer.discard_rejected_insert_input(&input)
                || buffer.handle_pending_search(&input, &mut session)
            {
                None
            } else {
                buffer.handle_search_prompt(input, &mut session)
            };
            self.message = self.diff_text()?.message.clone();
            return self.finish_tree_text_search(effect);
        }
        if buffer.modal.is_idle_normal() {
            if reader
                && matches!(
                    input,
                    Input::Escape | Input::Control('c') | Input::Char('q')
                )
            {
                self.dismiss_comparison_hunk();
                return None;
            }
            if input == Input::Char('q') {
                return self.execute(Command::Quit { force: false });
            }
            if input == Input::Enter && tree {
                if tree_visible {
                    return self.enter_diff_tree();
                }
                self.message = "Resize to see the Changes tree".into();
                return None;
            }
        }
        let (buffer, mut session) = self.diff_edit_session()?;
        buffer.message.clear();
        let command = buffer.editing_command(input, &mut session)?;
        match command {
            Command::Pane(PaneCommand::FollowFile { .. }) if reader => {
                self.follow_comparison_file()
            }
            Command::Pane(PaneCommand::Coverage(command)) if reader => {
                self.dispatch_coverage(command)
            }
            Command::Pane(PaneCommand::Focus(crate::editing::panes::Direction::Left, _))
                if reader && tree_visible =>
            {
                self.dismiss_comparison_hunk();
                self.execute(command)
            }
            Command::DiffFileJump { .. } if reader => match self.route_diff_command(&command) {
                Routing::Effect(effect) => Some(effect),
                _ => None,
            },
            Command::OpenPrompt { prefix: ':', count } => {
                if reader {
                    self.diff_text_mut()?.modal.begin_prompt(':', count);
                    self.message = "Comparison is read-only · Enter or Esc to resume".into();
                } else {
                    self.open_prompt(':', count);
                }
                None
            }
            command
                if !reader
                    && (is_global_diff_command(&command)
                        || matches!(
                            command,
                            Command::Pane(
                                PaneCommand::FollowFile { .. }
                                    | PaneCommand::ContextExplorer { .. }
                            ) | Command::DiffFileJump { .. }
                                | Command::GitJump { .. }
                                | Command::GitPreview
                                | Command::GitStageProject
                                | Command::RepeatEx
                        )) =>
            {
                self.execute(command)
            }
            command => self.execute_diff_text(command),
        }
    }

    pub(in crate::workspace) fn focus_comparison_hunk(&mut self, row: usize) {
        let pane = self.active_pane();
        let id = self.active_document_id();
        self.remember_comparison_viewport();
        let Some(preview) = &mut self.preview else {
            return;
        };
        let PreviewContent::ComparisonHunk { hunk, .. } = &preview.content else {
            return;
        };
        let mut reader = PatchText::new([hunk], false, pane, id);
        text::land(&mut reader.buffer, row, 0);
        preview.comparison = Some(Box::new(reader));
        preview.cursor.focused = true;
        self.prepare_diff_text(pane, self.active_pane_area());
    }

    pub(super) fn follow_comparison_file(&mut self) -> Option<Effect> {
        let viewer = self.diff_viewer(self.active_pane())?;
        if viewer.editable {
            self.dismiss_comparison_hunk();
            return None;
        }
        let Some(file) = &viewer.data.selected else {
            self.message = "No working file for this comparison".into();
            return None;
        };
        let path = file.path.clone();
        if !self.can_add_tab() {
            return None;
        }
        self.request_open(path, None, OpenIntent::ComparisonFile)
    }
}

pub(super) fn is_global_diff_command(command: &Command) -> bool {
    use Command::*;
    matches!(
        command,
        Pane(
            PaneCommand::Focus(..)
                | PaneCommand::Cycle { .. }
                | PaneCommand::Previous
                | PaneCommand::SwitchTab { .. }
                | PaneCommand::NewTab(_)
                | PaneCommand::CloseTab
                | PaneCommand::Close
                | PaneCommand::Coverage(_)
                | PaneCommand::GitDiff(_)
                | PaneCommand::RefreshDiffList
                | PaneCommand::DiffStage(_)
                | PaneCommand::Explorer { .. }
                | PaneCommand::ContextExplorer { .. }
                | PaneCommand::Open { path: Some(_), .. }
                | PaneCommand::SwitchDocument { .. }
                | PaneCommand::AlternateDocument
                | PaneCommand::Equalize
                | PaneCommand::Resize { .. }
        ) | Quit { .. }
            | QuitAll { .. }
            | CloseBuffer { .. }
            | RepeatEx
            | PickDocuments
            | PickKeybindings
            | ProjectRoot(_)
            | AutoProjectRoot
            | ToggleBottomTerminal
            | ShowUsage
            | ShowMessages
            | ShowHealth(_)
    )
}
