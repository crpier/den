//! Pi owns discovered resources. Den owns what selecting a terminal action does.
use std::collections::BTreeSet;

use crate::{
    document::Transaction,
    editing::{Command, Input, Mode, Motion, Placement},
    workspace::{
        InputOwner,
        pi::{MAX_DRAFT_BYTES, PiCommandKind, PiDiscoveredCommand},
    },
};

use super::{Effect, PiCommand, PiRequest, Routing, Workspace};

#[cfg(test)]
mod tests;

const ACTIONS: &[(&str, &str, Action)] = &[
    ("/model", "Choose a model", Action::Model),
    ("/resume", "Find a saved conversation", Action::Resume),
    ("/thinking", "Choose thinking effort", Action::Thinking),
    ("/new", "Start a fresh conversation", Action::New),
    ("/name", "Name this conversation", Action::Name),
    ("/compact", "Compact after pending work", Action::Compact),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Model,
    Resume,
    Thinking,
    New,
    Name,
    Compact,
}

fn action(label: &str) -> Option<Action> {
    ACTIONS
        .iter()
        .find_map(|&(name, _, action)| (name == label).then_some(action))
}

fn unsupported_terminal_action(label: &str) -> bool {
    matches!(
        label,
        "/settings"
            | "/scoped-models"
            | "/login"
            | "/logout"
            | "/llama"
            | "/session"
            | "/tree"
            | "/fork"
            | "/clone"
            | "/import"
            | "/copy"
            | "/export"
            | "/share"
            | "/bug"
            | "/trust"
            | "/mcp"
            | "/reload"
            | "/hotkeys"
            | "/changelog"
            | "/quit"
    )
}

#[derive(Default)]
pub(super) struct Catalog {
    sequence: u64,
    epoch: Option<u64>,
    pending: Option<u64>,
    discovered: Vec<PiDiscoveredCommand>,
    error: Option<String>,
}

pub(in crate::workspace) struct Row<'a> {
    pub(crate) label: &'a str,
    pub(crate) kind: PiCommandKind,
    pub(crate) detail: &'a str,
    pub(crate) origin: Option<&'a str>,
}

impl Workspace {
    pub(in crate::workspace) fn pi_command_epoch(&self) -> Option<u64> {
        self.attached_pi_generation()
            .map(|_| self.pi.selection_epoch)
    }

    pub(in crate::workspace) fn pi_command_rows(&self) -> impl Iterator<Item = Row<'_>> {
        ACTIONS
            .iter()
            .map(|&(label, detail, _)| Row {
                label,
                kind: PiCommandKind::Action,
                detail,
                origin: None,
            })
            .chain(
                self.pi
                    .commands
                    .discovered
                    .iter()
                    .filter(|_| self.pi.commands.epoch == self.pi_command_epoch())
                    .map(|command| Row {
                        label: &command.label,
                        kind: command.kind,
                        detail: &command.detail,
                        origin: command.origin.as_deref(),
                    }),
            )
    }

    pub(in crate::workspace) fn pi_command_notice(&self) -> Option<&str> {
        if self.attached_pi_generation().is_none() {
            Some("Pi session changed")
        } else if self.pi.commands.pending.is_some() {
            Some("Discovering Pi commands…")
        } else {
            self.pi.commands.error.as_deref()
        }
    }

    pub(super) fn discover_pi_commands_on_attach(&mut self) -> Option<PiRequest> {
        if self.pi.commands.epoch == self.pi_command_epoch() {
            return None;
        }
        self.refresh_pi_commands()
    }

    pub(in crate::workspace) fn refresh_pi_commands(&mut self) -> Option<PiRequest> {
        let epoch = self.pi_command_epoch()?;
        let catalog = &mut self.pi.commands;
        if catalog.epoch != Some(epoch) {
            catalog.epoch = Some(epoch);
            catalog.discovered.clear();
            catalog.pending = None;
        }
        if catalog.pending.is_some() {
            return None;
        }
        catalog.sequence = catalog.sequence.wrapping_add(1);
        catalog.pending = Some(catalog.sequence);
        catalog.error = None;
        Some(PiRequest::DiscoverCommands(catalog.sequence))
    }

    pub(super) fn finish_pi_command_discovery(
        &mut self,
        request: u64,
        result: Result<Vec<PiDiscoveredCommand>, String>,
    ) {
        let epoch = self.pi.selection_epoch;
        let catalog = &mut self.pi.commands;
        if catalog.pending != Some(request) || catalog.epoch != Some(epoch) {
            return;
        }
        catalog.pending = None;
        match result {
            Ok(mut commands) => {
                let mut seen = BTreeSet::new();
                // Pi resolves extension commands before template and skill expansion.
                commands.sort_by_key(|row| row.kind != PiCommandKind::Extension);
                commands.retain(|row| {
                    action(&row.label).is_none()
                        && !unsupported_terminal_action(&row.label)
                        && seen.insert(row.label.clone())
                });
                commands.sort_unstable_by(|a, b| a.label.cmp(&b.label));
                catalog.discovered = commands;
                self.update_pi_command_completion();
            }
            Err(error) => catalog.error = Some(format!("Pi command discovery: {error}")),
        }
        self.update_pi_commands_picker();
    }

    pub(super) fn start_pi_commands(&mut self) -> Option<Effect> {
        let Some(epoch) = self.pi_command_epoch() else {
            self.message = "Attach Pi before browsing its commands".into();
            return None;
        };
        if !self.is_pi_tab()
            || (!self.document.is_pi_draft()
                && self.pi.transcript != Some(self.active_document_id()))
        {
            self.message = "Open the Pi transcript or draft to browse its commands".into();
            return None;
        }
        let request = self.discover_pi_commands_on_attach();
        self.start_pi_commands_picker(epoch);
        request.map(Effect::Pi)
    }

    fn pi_command_selection_is_current(&mut self, epoch: u64) -> bool {
        if self.pi_command_epoch() == Some(epoch) {
            return true;
        }
        self.message = "Pi session changed; command not selected".into();
        false
    }

    pub(in crate::workspace) fn complete_pi_action(
        &mut self,
        epoch: u64,
        label: &str,
        start: usize,
    ) -> Option<Effect> {
        if !self.pi_command_selection_is_current(epoch) {
            return None;
        }
        let action = action(label)?;
        let cursor = self.view.cursor;
        let standalone_token_end =
            (start == 0 && cursor == self.document.len() && self.document.rich_spans().is_empty())
                .then_some(cursor);
        self.open_pi_action(action, "", standalone_token_end)
    }

    pub(in crate::workspace) fn select_pi_command(
        &mut self,
        epoch: u64,
        label: &str,
    ) -> Option<Effect> {
        if !self.pi_command_selection_is_current(epoch) {
            return None;
        }
        if let Some(action) = action(label) {
            return self.open_pi_action(action, "", None);
        }
        let Some(kind) = self
            .pi_command_rows()
            .find(|row| row.label == label)
            .map(|row| row.kind)
        else {
            self.message = "Pi command is no longer available".into();
            return None;
        };
        if !self.focus_pi_draft() {
            return None;
        }
        // Templates and extension commands are recognized only at the start.
        // Skills can also be literal mentions at the caret. Never replace draft
        // text from the standalone picker; only autocomplete edits a prefix.
        let at = if kind == PiCommandKind::Skill {
            self.view.cursor
        } else {
            0
        };
        let text = self.document.snapshot();
        let before = text.byte_slice(..at).chars().next_back();
        let after = text.byte_slice(at..).chars().next();
        let left = if before.is_some_and(|ch| !ch.is_whitespace()) {
            " "
        } else {
            ""
        };
        let right = if after.is_some_and(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let replacement = format!("{left}{label}{right}");
        if self.document.len() + replacement.len() > MAX_DRAFT_BYTES {
            self.message = "Pi command does not fit the draft; draft kept".into();
            return None;
        }
        if kind != PiCommandKind::Skill {
            self.execute(Command::Move(Motion::FirstLine));
            self.execute(Command::Move(Motion::LineStart));
        }
        if self.modal.mode() != Mode::Insert {
            self.modal.cancel_pending();
            self.execute(Command::EnterInsert(Placement::Here));
        }
        self.execute(Command::AcceptCompletion {
            prefix: String::new(),
            replacement,
            call: None,
        })
    }

    fn open_pi_action(
        &mut self,
        action: Action,
        args: &str,
        standalone_token_end: Option<usize>,
    ) -> Option<Effect> {
        let effect = match action {
            Action::Model => self.pi_command(PiCommand::Model),
            Action::Resume => self.pi_command(PiCommand::Sessions),
            Action::Thinking => self.pi_command(PiCommand::Thinking),
            Action::Name if args.is_empty() => {
                self.seed_pi_rename(standalone_token_end);
                return None;
            }
            Action::Name => {
                self.seed_command_prompt(&format!("piname {args}"));
                return None;
            }
            Action::New | Action::Compact => {
                self.consume_pi_action_token(standalone_token_end);
                self.seed_command_prompt(if action == Action::New {
                    "pinew"
                } else {
                    "picompact "
                });
                return None;
            }
        };
        // These pickers open synchronously on success and don't capture a draft
        // revision. Consume before returning their effect, never on a reply.
        if effect.is_some() {
            self.consume_pi_action_token(standalone_token_end);
        }
        effect
    }

    pub(super) fn seed_pi_rename(&mut self, standalone_token_end: Option<usize>) {
        if !self.pi_can_change_settings() {
            self.message = "Attach an idle Pi session to name it".into();
            return;
        }
        self.consume_pi_action_token(standalone_token_end);
        self.seed_command_prompt("piname ");
    }

    fn consume_pi_action_token(&mut self, end: Option<usize>) {
        let Some(end) = end else { return };
        // Keep typing the prefix, consuming it, and any subsequent typing in
        // separate undo units. Do not replay an action acceptance as typing.
        self.editor().finish_interrupted_insert_recipe();
        self.document.end_group(end);
        self.edit_state.insert_origin = end;
        self.editor()
            .apply_edits(Transaction::replace(0..end, ""), 0);
        self.editor().begin_insert();
        self.edit_state.pending_recipe = Some((
            self.document.revision(),
            vec![Command::EnterInsert(Placement::Here)],
        ));
        self.prepare_active_viewport();
    }

    /// Follow-up keys already queued for the draft must not land in a picker
    /// or in the editable confirmation prompt opened by a Pi action.
    pub fn pi_action_needs_fence(&self, input: &Input) -> bool {
        if !matches!(input, Input::Tab | Input::Control('y' | '\r'))
            || self.input_owner() != InputOwner::Editor
            || !self.document.is_pi_draft()
        {
            return false;
        }
        if *input == Input::Tab {
            return self.completing_pi_action();
        }
        let line = self.document.line(0);
        let name = line.split(char::is_whitespace).next().unwrap_or_default();
        action(name).is_some_and(|action| action != Action::Compact)
    }

    pub(super) fn route_pi_draft_command(&mut self, steer: bool) -> Routing {
        if self.document.is_empty() || self.document.snapshot().byte(0) != b'/' {
            return Routing::PassThrough;
        }
        let draft = self.pi_draft_text();
        let (name, args) = draft
            .split_once(char::is_whitespace)
            .unwrap_or((&draft, ""));
        if unsupported_terminal_action(name) {
            self.message = format!("{name} is a native Pi terminal action; draft kept");
            return Routing::Handled;
        }
        let Some(action) = action(name).filter(|action| *action != Action::Compact) else {
            return Routing::PassThrough; // Delivery handles explicit /compact [instructions].
        };
        if steer {
            self.message = "Use Ctrl-y to open a Pi action, not Ctrl-g; draft kept".into();
            return Routing::Handled;
        }
        let args = args.trim();
        if !args.is_empty()
            && (action != Action::Name || args.len() > 256 || args.chars().any(char::is_control))
        {
            self.message = format!("Use {name} on its own to open the Pi action; draft kept");
            return Routing::Handled;
        }
        Routing::handled(self.open_pi_action(action, args, None))
    }
}
