//! Local shortcut tips from interactive commands, not macro or dot replay.
use super::{
    Command, DocumentId, Effect, Input, Mode, Motion, Operator, PaneId, PiControl, PiQueueKind,
    PiRequest, Target, Workspace,
};
use crate::editing::panes::{
    Axis, DiffColumns, GitDiffOptions, PaneCommand, PiCommand, PiHistoryAction,
};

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
        let input = self.focused_input();
        if input.pending_keys.is_empty() || !input.owner.uses_window_modal() {
            return None;
        }
        Some(self.coaching.last_key? + PREFIX_PAUSE)
    }

    pub(crate) fn prefix_suggestions(&self, now: Instant) -> Vec<String> {
        if self.prefix_deadline().is_none_or(|at| now < at) {
            return Vec::new();
        }
        let input = self.focused_input();
        super::keybindings::continuations(
            self.buffer_keymap_scope(),
            input.mode,
            input.pending_keys,
        )
    }

    pub fn take_shortcut_tip(&mut self) -> Option<&'static str> {
        self.coaching.pending_tip.take()
    }

    pub(super) fn execute_ex_with_coaching(&mut self, command: Command) -> Option<Effect> {
        use Command::Pane;
        use PaneCommand::Pi;

        let keep_pi_draft = command == Command::Save && self.document.is_pi_draft();
        let stash_revision =
            matches!(command, Pane(Pi(PiCommand::Stash))).then(|| self.document.revision());
        let compact_without_instructions = matches!(
            &command,
            Pane(Pi(PiCommand::Compact(instructions))) if instructions.is_empty()
        );
        let tip = if self.modal.mode() == Mode::Normal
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
                Command::Save if keep_pi_draft => {
                    Some("Tip: Ctrl-s keeps the Pi draft without sending")
                }
                Pane(Pi(PiCommand::Queue)) if self.pi_queue_focused() => {
                    Some("Tip: Space Space u returns from the Pi queue to the draft")
                }
                command => ex_shortcut(command),
            }
        } else {
            None
        };
        let effect = self.execute(command);
        // Some Pi commands report progress or confirm a local change. Coach
        // those successes too, without mistaking a refusal for feedback.
        if tip.is_some()
            && !self.should_quit
            && (self.message.is_empty()
                || keep_pi_draft
                || stash_revision.is_some_and(|revision| self.document.revision() != revision)
                || compact_without_instructions
                    && self
                        .pi_queue_rows()
                        .any(|row| row.kind == PiQueueKind::Compact)
                || matches!(
                    &effect,
                    Some(
                        Effect::AttachImage(_)
                            | Effect::PiHistory(_)
                            | Effect::Pi(PiRequest::Control(PiControl::New))
                    )
                ))
        {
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
        let observe = self.modal.mode() == Mode::Normal;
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
        PickRegisters => "Tip: s then \" finds local registers",
        ClearSearchHighlight => "Tip: Esc clears search highlights",
        Quit { force: false } => "Tip: Ctrl-w q closes the window or quits",
        Quit { force: true } => "Tip: ZQ closes the window or quits without saving",
        CloseBuffer { force: false } => "Tip: Space d closes the buffer",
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
        Pane(ToggleRenderedMarkdown) => "Tip: gm toggles rendered Markdown",
        Pane(Explorer { left: true }) => "Tip: Space e opens Explorer on the left",
        Pane(GitDiff(GitDiffOptions {
            all: true,
            staged: false,
            here: false,
            tree: true,
            columns: DiffColumns::Auto,
        })) => "Tip: gD opens repository changes",
        Pane(Pi(PiCommand::Open(None))) => "Tip: Space Space p starts Pi or focuses its prompt",
        Pane(Pi(PiCommand::Prompt)) => "Tip: Space Space i starts editing the Pi draft",
        Pane(Pi(PiCommand::History(PiHistoryAction::Open))) => {
            "Tip: Space Space B reads saved Pi history"
        }
        Pane(Pi(PiCommand::Stash)) => "Tip: Space Space z stashes the Pi draft",
        Pane(Pi(PiCommand::PasteImage)) => "Tip: Space Space v attaches a clipboard image",
        Pane(Pi(PiCommand::ChooseImage)) => "Tip: Space Space o opens the image attachment prompt",
        Pane(Pi(PiCommand::Queue)) => "Tip: Space Space u focuses the Pi queue",
        Pane(Pi(PiCommand::Commands)) => "Tip: Space Space / browses Pi actions and resources",
        Pane(Pi(PiCommand::Tools)) => "Tip: Space Space t cycles Pi tool display",
        Pane(Pi(PiCommand::ToggleThinking)) => "Tip: Space Space T toggles visible Pi thinking",
        Pane(Pi(PiCommand::Find)) => "Tip: Space Space f finds an exchange in the Pi transcript",
        Pane(Pi(PiCommand::Model)) => "Tip: Space Space m chooses the Pi model",
        Pane(Pi(PiCommand::CycleModel)) => "Tip: Space Space M cycles the Pi model",
        Pane(Pi(PiCommand::Thinking)) => "Tip: Space Space h chooses the Pi thinking level",
        Pane(Pi(PiCommand::CycleThinking)) => "Tip: Space Space H cycles the Pi thinking level",
        Pane(Pi(PiCommand::New)) => "Tip: Space Space n starts a fresh Pi session",
        Pane(Pi(PiCommand::Sessions)) => "Tip: Space Space s finds saved Pi sessions",
        Pane(Pi(PiCommand::Abort)) => "Tip: Space Space a in Normal mode aborts the Pi turn",
        Pane(Pi(PiCommand::Compact(instructions))) if instructions.is_empty() => {
            "Tip: Space Space C requests compaction after pending work"
        }
        Pane(Pi(PiCommand::Close)) => "Tip: Space Space c closes the Pi session",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::Modal,
        workspace::{PiEvent, PiUpdate},
    };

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

        for c in "  ".chars() {
            w.handle(Input::Char(c));
        }
        let rows = w.prefix_suggestions(w.prefix_deadline().unwrap());
        for key in ["Space Space B ", "Space Space C "] {
            assert!(rows.iter().any(|row| row.starts_with(key)), "{rows:?}");
        }
        assert!(w.handle(Input::Char('C')).is_none());
        assert!(w.message.contains("before requesting compaction"));
        assert!(w.take_shortcut_tip().is_none());
        w.take_feedback();
        press(&mut w, "v  C");
        assert!(matches!(w.modal.mode(), Mode::Visual(_)));
        assert!(w.message.is_empty());
        w.handle(Input::Escape);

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

    fn press(w: &mut Workspace, text: &str) -> Option<Effect> {
        let mut effect = None;
        for ch in text.chars() {
            let input = match ch {
                '\n' => Input::Enter,
                '\x1b' => Input::Escape,
                '\x03' => Input::Control('c'),
                '\x13' => Input::Control('s'),
                key => Input::Char(key),
            };
            if let Some(next) = w.handle(input) {
                assert!(effect.replace(next).is_none());
            }
        }
        effect
    }

    fn started_pi() -> (Workspace, u64) {
        let mut w = Workspace::new(crate::document::Document::from_text("source"));
        w.layout_panes(100, 30);
        let Some(Effect::Pi(PiRequest::Open { generation, .. })) = press(&mut w, "  p") else {
            panic!("expected a Pi open request: {}", w.message);
        };
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ready,
        });
        (w, generation)
    }

    #[test]
    fn pi_draft_colon_tips_preserve_action_feedback_and_skip_refusals() {
        let (mut w, _) = started_pi();
        press(&mut w, ":pistash\n");
        assert!(w.message.contains("empty"));
        assert_eq!(w.take_shortcut_tip(), None);

        press(&mut w, "\nparked draft\x1b");
        for (keys, tip) in [
            ("\x13", None),
            (
                ":w\n",
                Some("Tip: Ctrl-s keeps the Pi draft without sending"),
            ),
        ] {
            assert!(press(&mut w, keys).is_none());
            assert_eq!(w.take_shortcut_tip(), tip);
            assert!(w.take_feedback().contains("kept in memory"));
            assert_eq!(w.document.snapshot().to_string(), "parked draft");
        }
        assert!(press(&mut w, ":pistash\n").is_none());
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space z stashes the Pi draft")
        );
        assert!(w.take_feedback().contains("Stashed Pi draft"));
        assert!(w.document.is_empty());

        assert!(press(&mut w, ":piattach\n").is_none());
        assert_eq!(w.prompt().unwrap().text, "piattach ");
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space o opens the image attachment prompt")
        );
        press(&mut w, "\x03");
        assert!(matches!(
            press(&mut w, ":pipaste\n"),
            Some(Effect::AttachImage(_))
        ));
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space v attaches a clipboard image")
        );
        assert!(w.take_feedback().contains("Reading image"));
        assert!(press(&mut w, ":pipaste\n").is_none());
        assert_eq!(w.take_shortcut_tip(), None);
        assert!(w.take_feedback().contains("still finishing"));
    }

    #[test]
    fn pi_compaction_queue_and_history_are_discoverable_without_dispatching_a_prompt() {
        let (mut w, generation) = started_pi();
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Busy,
        });
        for (keys, tip) in [
            (":picompact keep context\n", None),
            (
                ":picompact\n",
                Some("Tip: Space Space C requests compaction after pending work"),
            ),
            ("  C", None),
        ] {
            assert!(press(&mut w, keys).is_none());
            assert_eq!(w.take_shortcut_tip(), tip);
            assert!(w.take_feedback().is_empty());
            assert_eq!(w.pi_pending_label().as_deref(), Some("Compact queued"));
            assert_eq!(w.pi_queue_count(), 1);
        }
        assert!(press(&mut w, ":piqueue\n").is_none());
        assert!(w.pi_queue_focused());
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space u focuses the Pi queue")
        );
        assert!(press(&mut w, ":piqueue\n").is_none());
        assert!(!w.pi_queue_focused());
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space u returns from the Pi queue to the draft")
        );

        assert!(press(&mut w, ":pih").is_none());
        let suggestions = w.prompt_suggestions().unwrap();
        assert_eq!(suggestions.rows, ["pihistory"]);
        assert!(suggestions.is_completion(0));
        assert!(w.handle(Input::Tab).is_none());
        assert!(w.handle(Input::Enter).is_none());
        assert!(w.take_feedback().contains("No saved history"));
        assert_eq!(w.take_shortcut_tip(), None);
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SessionFile("fixture.jsonl".into()),
        });
        assert!(matches!(
            press(&mut w, ":pihistory\n"),
            Some(Effect::PiHistory(_))
        ));
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Space Space B reads saved Pi history")
        );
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
            ("bdelete", &[Char(' '), Char('d')]),
            ("sp", &[Control('w'), Char('s')]),
            ("vs", &[Control('w'), Char('v')]),
            ("close", &[Control('w'), Char('c')]),
            ("only", &[Control('w'), Char('o')]),
            ("bnext", &[Char(']'), Char('b')]),
            ("bprevious", &[Char('['), Char('b')]),
            ("render", &[Char('g'), Char('m')]),
            ("gitdiffall", &[Char('g'), Char('D')]),
            ("pi", &[Char(' '), Char(' '), Char('p')]),
            ("piprompt", &[Char(' '), Char(' '), Char('i')]),
            ("piqueue", &[Char(' '), Char(' '), Char('u')]),
            ("picommands", &[Char(' '), Char(' '), Char('/')]),
            ("pitools", &[Char(' '), Char(' '), Char('t')]),
            ("pithinkingview", &[Char(' '), Char(' '), Char('T')]),
            ("pifind", &[Char(' '), Char(' '), Char('f')]),
            ("pimodel", &[Char(' '), Char(' '), Char('m')]),
            ("pimodelnext", &[Char(' '), Char(' '), Char('M')]),
            ("pithinking", &[Char(' '), Char(' '), Char('h')]),
            ("pithinkingnext", &[Char(' '), Char(' '), Char('H')]),
            ("pinew", &[Char(' '), Char(' '), Char('n')]),
            ("pihistory", &[Char(' '), Char(' '), Char('B')]),
            ("pistash", &[Char(' '), Char(' '), Char('z')]),
            ("piattach", &[Char(' '), Char(' '), Char('o')]),
            ("pipaste", &[Char(' '), Char(' '), Char('v')]),
            ("picompact", &[Char(' '), Char(' '), Char('C')]),
            ("registers", &[Char('s'), Char('"')]),
            ("reg", &[Char('s'), Char('"')]),
            ("pisessions", &[Char(' '), Char(' '), Char('s')]),
            ("pisession", &[Char(' '), Char(' '), Char('s')]),
            ("piabort", &[Char(' '), Char(' '), Char('a')]),
            ("piclose", &[Char(' '), Char(' '), Char('c')]),
        ];
        for (text, keys) in pairs {
            let mut prompt = Modal::default();
            prompt.handle(Char(':'));
            let command = prompt.parse_prompt(text).unwrap();
            assert!(ex_shortcut(&command).is_some(), ":{text}");
            assert!(crate::editing::usage::EX_NAMES.contains(text), ":{text}");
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
            "piattach screenshot.png",
            "pihistory older",
            "pihistory newer",
            "pihistory live",
            "picompact preserve the tests",
        ] {
            assert_eq!(
                ex_shortcut(&prompt.parse_prompt(text).unwrap()),
                None,
                ":{text}"
            );
        }
    }
}
