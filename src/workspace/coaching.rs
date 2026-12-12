//! Local shortcut tips from interactive commands, not macro or dot replay.
use super::{
    Command, DocumentId, Effect, Input, Mode, Motion, Operator, PaneId, Target, Workspace,
};
use crate::editing::panes::{Axis, DiffColumns, GitDiffOptions, PaneCommand, PiCommand};

use std::time::{Duration, Instant};

const PREFIX_PAUSE: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Coaching {
    pub(super) last_key: Option<Instant>,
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
    pub(crate) fn show_startup_hint(&self) -> bool {
        self.coaching.last_key.is_none()
            && self.document.is_empty()
            && !self.document.is_dirty()
            && self.document.path().is_none()
            && self.document.web_url().is_none()
            && self.modal.mode() == Mode::Normal
            && self.pane_count() == 1
            && self.open_buffers().nth(1).is_none()
            && !self.is_terminal_buffer(self.active_document_id())
    }

    pub(crate) fn prefix_deadline(&self) -> Option<Instant> {
        if self.modal.pending_keys().is_empty()
            || self.picker().is_some()
            || self.prompt().is_some()
            || self.history_selection.is_some()
            || self.active_report().is_some()
            || self.terminal_input_mode()
            || self.quickfix_focused()
        {
            return None;
        }
        Some(self.coaching.last_key? + PREFIX_PAUSE)
    }

    pub(crate) fn prefix_suggestions(&self, now: Instant) -> Vec<String> {
        if self.prefix_deadline().is_none_or(|at| now < at) {
            return Vec::new();
        }
        super::keybindings::continuations(
            self.buffer_keymap_scope(),
            self.modal.mode(),
            self.modal.pending_keys(),
        )
    }

    pub fn take_shortcut_tip(&mut self) -> Option<&'static str> {
        self.coaching.pending_tip.take()
    }

    pub(super) fn execute_ex_with_coaching(&mut self, command: Command) -> Option<Effect> {
        let tip = if self.prompt_limit.is_none()
            && self.modal.mode() == Mode::Normal
            && !self.quickfix_focused()
            && !self.diff_tool_focus()
        {
            match &command {
                // These keys are contextual rather than parser-level aliases.
                Command::Pane(PaneCommand::Explorer { left: false })
                    if self.diff_viewer(self.active_pane()).is_none() =>
                {
                    Some("Tip: Space E opens Explorer here")
                }
                command => ex_shortcut(command),
            }
        } else {
            None
        };
        let effect = self.execute(command);
        if tip.is_some() && self.message.is_empty() && !self.should_quit {
            self.coaching.pending_tip = tip;
        }
        effect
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
            let opening_comment = matches!(command, Command::OpenComment { .. });
            let effect = self.execute(command);
            if expects_insert
                && self.modal.mode() != Mode::Insert
                && !self.terminal_input_mode()
                && !self.message.is_empty()
            {
                self.modal.reject_insert_body();
                if opening_comment {
                    self.modal.insert_rejection = Some(crate::editing::InsertRejection::Comment);
                }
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

/// Match the parsed operation, not the command name: aliases share a tip,
/// but flags, operands, or force modifiers can change what the command does.
fn ex_shortcut(command: &Command) -> Option<&'static str> {
    use Command::*;
    use PaneCommand::*;

    Some(match command {
        Save => "Tip: Ctrl-s saves the file",
        PickGitFiles { query: "" } => "Tip: sf finds Git files",
        PickDocuments => "Tip: s then Space finds open buffers",
        ClearSearchHighlight => "Tip: Esc clears search highlights",
        Quit { force: false } => "Tip: Ctrl-w q closes the window or quits",
        Quit { force: true } => "Tip: ZQ closes the window or quits without saving",
        CloseBuffer { force: false } => "Tip: Space bd closes the buffer",
        Pane(Split(Axis::Rows)) => "Tip: Ctrl-w s splits below",
        Pane(Split(Axis::Columns)) => "Tip: Ctrl-w v splits right",
        Pane(Close) => "Tip: Ctrl-w c closes the window",
        Pane(Only) => "Tip: Ctrl-w o closes the other windows",
        Pane(SwitchDocument {
            backward: false,
            count: 1,
        }) => "Tip: ]b switches to the next buffer",
        Pane(SwitchDocument {
            backward: true,
            count: 1,
        }) => "Tip: [b switches to the previous buffer",
        Pane(ToggleRenderedMarkdown) => "Tip: Space m toggles rendered Markdown",
        Pane(Explorer { left: true }) => "Tip: Space e opens Explorer on the left",
        Pane(GitDiff(GitDiffOptions {
            all: true,
            staged: false,
            here: false,
            tree: true,
            columns: DiffColumns::Auto,
        })) => "Tip: Space gd opens repository changes",
        Pane(Pi(PiCommand::Open(None))) => "Tip: Space pp starts Pi or focuses its prompt",
        Pane(Pi(PiCommand::Prompt)) => "Tip: Space pi starts editing the Pi draft",
        Pane(Pi(PiCommand::Tools)) => "Tip: Space pt cycles Pi tool display",
        Pane(Pi(PiCommand::Model)) => "Tip: Space pm chooses the Pi model",
        Pane(Pi(PiCommand::Sessions)) => "Tip: Space ps finds saved Pi sessions",
        Pane(Pi(PiCommand::Abort)) => "Tip: Space pa in Normal mode aborts the Pi turn",
        Pane(Pi(PiCommand::Close)) => "Tip: Space pc closes the Pi session",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::Modal;

    #[test]
    fn prefix_help_waits_for_a_pause_and_tracks_the_current_chord() {
        let mut w = Workspace::new(crate::document::Document::from_text(""));
        w.handle(Input::Char('s'));
        let first = w.prefix_deadline().unwrap();
        assert!(
            w.prefix_suggestions(first - Duration::from_millis(1))
                .is_empty()
        );
        assert!(
            w.prefix_suggestions(first)
                .iter()
                .any(|row| row.starts_with("sf "))
        );
        w.handle(Input::Char('g'));
        let rows = w.prefix_suggestions(w.prefix_deadline().unwrap());
        assert!(rows.iter().any(|row| row.starts_with("sgb ")));
        assert!(rows.iter().all(|row| row.starts_with("sg")));
        w.handle(Input::Escape);
        assert!(w.prefix_deadline().is_none());

        for (prefix, expected) in [(" ", "Space "), ("2d3i", "diw "), ("gg", "")] {
            for c in prefix.chars() {
                w.handle(Input::Char(c));
            }
            if expected.is_empty() {
                assert!(w.prefix_deadline().is_none());
            } else {
                let rows = w.prefix_suggestions(w.prefix_deadline().unwrap());
                assert!(rows.iter().any(|row| row.starts_with(expected)), "{rows:?}");
            }
            w.handle(Input::Escape);
        }
        w.handle(Input::Control('w'));
        let rows = w.prefix_suggestions(w.prefix_deadline().unwrap());
        assert!(rows.iter().any(|row| row.starts_with("Ctrl-w s ")));
        w.handle(Input::Escape);
        w.handle(Input::Char('i'));
        w.handle(Input::Char('s'));
        assert!(w.prefix_deadline().is_none());
    }

    #[test]
    fn tips_point_to_keys_that_parse_to_the_same_command() {
        use Input::{Char, Control, Escape};
        let pairs: &[(&str, &[Input])] = &[
            ("write", &[Control('s')]),
            ("files", &[Char('s'), Char('f')]),
            ("buffers", &[Char('s'), Char(' ')]),
            ("nohlsearch", &[Escape]),
            ("quit", &[Control('w'), Char('q')]),
            ("quit!", &[Char('Z'), Char('Q')]),
            ("bdelete", &[Char(' '), Char('b'), Char('d')]),
            ("sp", &[Control('w'), Char('s')]),
            ("vs", &[Control('w'), Char('v')]),
            ("close", &[Control('w'), Char('c')]),
            ("only", &[Control('w'), Char('o')]),
            ("bnext", &[Char(']'), Char('b')]),
            ("bprevious", &[Char('['), Char('b')]),
            ("render", &[Char(' '), Char('m')]),
            ("gitdiffall", &[Char(' '), Char('g'), Char('d')]),
            ("pi", &[Char(' '), Char('p'), Char('p')]),
            ("piprompt", &[Char(' '), Char('p'), Char('i')]),
            ("pitools", &[Char(' '), Char('p'), Char('t')]),
            ("pimodel", &[Char(' '), Char('p'), Char('m')]),
            ("pisessions", &[Char(' '), Char('p'), Char('s')]),
            ("pisession", &[Char(' '), Char('p'), Char('s')]),
            ("piabort", &[Char(' '), Char('p'), Char('a')]),
            ("piclose", &[Char(' '), Char('p'), Char('c')]),
        ];
        for (text, keys) in pairs {
            let mut prompt = Modal::default();
            prompt.handle(Char(':'));
            let command = prompt.parse_prompt(text).unwrap();
            assert!(ex_shortcut(&command).is_some(), ":{text}");
            let mut normal = Modal::default();
            let (last, prefix) = keys.split_last().unwrap();
            for key in prefix {
                assert_eq!(normal.handle(key.clone()), None, ":{text}");
            }
            assert_eq!(normal.handle(last.clone()), Some(command), ":{text}");
        }
        let mut prompt = Modal::default();
        prompt.handle(Char(':'));
        // Explorer's tip is conditional on a successful open in an ordinary
        // tab. In a diff tab the shortcut and explicit command intentionally differ.
        assert_eq!(
            ex_shortcut(&prompt.parse_prompt("exploreleft").unwrap()),
            Some("Tip: Space e opens Explorer on the left")
        );
        for text in [
            "gitdiffall --here",
            "gitdiffall --no-tree",
            "gitdiffall --unified",
            "sp other.txt",
            "new",
            "bd!",
            "term",
            "pi abc123",
            "piname test session",
        ] {
            assert_eq!(
                ex_shortcut(&prompt.parse_prompt(text).unwrap()),
                None,
                ":{text}"
            );
        }
    }
}
