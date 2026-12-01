//! Local shortcut tips from completed interactive edits, not macro or dot replay.
use super::{
    Command, DocumentId, Effect, Input, Mode, Motion, Operator, PaneId, Target, Workspace,
};

#[derive(Default)]
pub(super) struct Coaching {
    left: Option<Position>,
    pending_tip: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    cursor: usize,
}

impl Workspace {
    pub fn take_shortcut_tip(&mut self) -> Option<&'static str> {
        self.coaching.pending_tip.take()
    }

    fn coaching_position(&self) -> Position {
        Position {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
            cursor: self.view.cursor,
        }
    }

    pub(super) fn forget_coaching_motion(&mut self) {
        self.coaching.left = None;
    }

    pub(super) fn handle_editing_key(&mut self, input: Input) -> Option<Effect> {
        let left = self.coaching.left.take();
        let observe = self.prompt_limit.is_none() && self.modal.mode() == Mode::Normal;
        let h = observe && input == Input::Char('h');
        let x = observe && input == Input::Char('x');
        let command = self.editing_command(input)?;
        let moved_left = h && command == Command::Move(Motion::Left);
        let delete_left = h
            && matches!(
                command,
                Command::Operate {
                    operator: Operator::Delete,
                    target: Target::Motion(Motion::Left),
                    ..
                }
            );
        let delete_after_move = x && command == Command::Delete;
        if !moved_left && !delete_left && !delete_after_move {
            // Rendered Markdown keeps ownership of the attempted Insert body
            // until Esc, even though it never enters Insert mode.
            let expects_insert = command.enters_insert()
                && self.document.web_url().is_none()
                && !self.is_terminal_buffer(self.active_document_id())
                && !self.is_explorer(self.active_document_id());
            let effect = self.execute(command);
            if expects_insert
                && self.modal.mode() != Mode::Insert
                && !self.terminal_input_mode()
                && !self.message.is_empty()
            {
                self.modal.reject_insert_body();
                if !self.message.ends_with("; Esc") {
                    self.message.insert_str(0, "Esc: ");
                }
            }
            return effect;
        }

        let before = self.coaching_position();
        let effect = self.execute(command);
        let after = self.coaching_position();
        if before.pane != after.pane || before.document != after.document {
            return effect;
        }
        if moved_left && after.cursor < before.cursor && after.revision == before.revision {
            self.coaching.left = Some(after);
        } else if after.revision != before.revision
            && (delete_left || (delete_after_move && left == Some(before)))
        {
            self.coaching.pending_tip = Some("Tip: X deletes the character to your left");
        }
        effect
    }
}
