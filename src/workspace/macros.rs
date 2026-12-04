//! Workspace-local sequences of frontend-independent commands.
use super::Workspace;
use crate::editing::{Command, MAX_COUNT, Mode, Operator};
use std::{collections::BTreeMap, sync::Arc};

const MAX_STEPS: usize = 10_000;
const MAX_TEXT: usize = 4 * 1024 * 1024;
const MAX_EDIT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
struct Step {
    mode: Mode,
    command: Command,
}

struct Recording {
    slot: char,
    steps: Vec<Step>,
    bytes: usize,
    unsupported: bool,
}

#[derive(Default)]
pub(super) struct Macros {
    slots: BTreeMap<char, Arc<[Step]>>,
    recording: Option<Recording>,
    last: Option<char>,
    stack: Vec<char>,
    steps_left: usize,
    text_left: usize,
    edit_bytes_left: usize,
    edits_left: usize,
    stopped: bool,
}

impl Macros {
    pub(super) fn swap_slots(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.slots, &mut other.slots);
        std::mem::swap(&mut self.last, &mut other.last);
    }

    fn text_size(command: &Command) -> usize {
        match command {
            Command::Insert(text) | Command::ReplaceGrapheme { text, .. } => text.len(),
            Command::AcceptCompletion {
                prefix,
                replacement,
                call,
            } => {
                prefix.len()
                    + replacement.len()
                    + call
                        .as_ref()
                        .and_then(|call| call.signature.as_ref())
                        .map_or(0, String::len)
            }
            Command::Counted { count, command } => count.saturating_mul(Self::text_size(command)),
            _ => 0,
        }
    }
    fn recordable(command: &Command) -> bool {
        if command.uses_clipboard_register() {
            return false;
        }
        match command {
            Command::Counted { command, .. } => Self::recordable(command),
            Command::Save
            | Command::SaveQuit
            | Command::CloseBuffer { .. }
            | Command::FormatDocument
            | Command::GitStage
            | Command::GitStageAll
            | Command::GitStageProject
            | Command::GitBlame { .. }
            | Command::GitBlameFile
            | Command::GitReset
            | Command::GitResetAll
            | Command::PickQuickfix
            | Command::QuickfixJump { .. }
            | Command::QuickfixEdge { .. }
            | Command::GitPreview
            | Command::GitJump { .. }
            | Command::Reload { .. }
            | Command::PickFilesystem
            | Command::PickDiagnostics
            | Command::PickChangedFiles
            | Command::PickBranches
            | Command::PickTodos
            | Command::PickKeybindings
            | Command::TodoJump { .. }
            | Command::HeadingJump { .. }
            | Command::PickMarkdownHeadings
            | Command::RenameSymbol
            | Command::QuickFixes
            | Command::SpellCheck(_)
            | Command::SoftWrap(_)
            | Command::SpellSuggestions
            | Command::AddSpelling
            | Command::CopyPath
            | Command::CopyLink
            | Command::ShowCwd
            | Command::CopyClipboard
            | Command::PasteClipboard
            | Command::Operate {
                operator: Operator::ClipboardYank,
                ..
            }
            | Command::ApplySelection {
                operator: Operator::ClipboardYank,
                ..
            }
            | Command::Quit { .. }
            | Command::QuitAll { .. }
            | Command::Pane(_)
            | Command::ProjectRoot(_)
            | Command::AutoProjectRoot
            | Command::DiagnosticDetails
            | Command::DiagnosticJump { .. }
            | Command::TraverseJumps { .. }
            | Command::NearbyBack
            | Command::Message(_)
            | Command::RecordMacro(_)
            | Command::OpenPrompt { .. }
            | Command::RepeatEx
            | Command::GrepWord
            | Command::LiveGrep { .. }
            | Command::PickRecentFiles
            | Command::PickProjects
            | Command::PickBookmarks
            | Command::BookmarkCurrent
            | Command::VisitBookmark(_)
            | Command::OpenTerminal
            | Command::ProjectTerminal
            | Command::ToggleBottomTerminal
            | Command::LazyGit
            | Command::PickGitFiles { .. }
            | Command::PickDocuments
            | Command::ShowHistory
            | Command::ShowUsage
            | Command::VisitHistory(_) => false,
            _ => true,
        }
    }
    pub(super) fn charge_edits(
        &mut self,
        transaction: &crate::document::Transaction,
        message: &mut String,
    ) -> bool {
        if self.stack.is_empty() {
            return true;
        }
        let bytes = transaction.edits.iter().fold(0usize, |sum, edit| {
            sum.saturating_add(edit.range.len())
                .saturating_add(edit.text.len())
        });
        let edits = transaction.edits.len();
        if self.stopped || bytes > self.edit_bytes_left || edits > self.edits_left {
            self.stopped = true;
            *message = "Macro playback stopped (edit budget exceeded)".into();
            return false;
        }
        self.edit_bytes_left -= bytes;
        self.edits_left -= edits;
        true
    }

    pub(super) fn route(&mut self, command: &Command, message: &mut String) -> bool {
        if self.stack.is_empty() {
            return true;
        }
        let text = Self::text_size(command);
        let steps = match command {
            Command::Counted { count, .. } => *count,
            Command::PlayMacro { .. } | Command::Repeat(_) => 1,
            _ => 1,
        };
        if self.stopped
            || steps > self.steps_left
            || text > self.text_left
            || !Self::recordable(command)
        {
            self.stopped = true;
            *message = "Macro playback stopped (limit or unsupported command)".into();
            return false;
        }
        self.steps_left -= steps;
        self.text_left -= text;
        true
    }
}

impl Workspace {
    pub(super) fn invalidate_macro_recording(&mut self) {
        if !self.repeating
            && !self.replaying_macro()
            && let Some(recording) = &mut self.macros.recording
            && !recording.unsupported
        {
            recording.unsupported = true;
            self.message = "Macro cannot record this action; press q to discard".into();
        }
    }

    pub(super) fn capture_macro_command(&mut self, command: &Command) {
        if self.repeating || self.replaying_macro() {
            return;
        }
        if !Macros::recordable(command) {
            let safe_to_skip = match command {
                Command::RecordMacro(_)
                | Command::Message(_)
                | Command::Save
                | Command::SaveQuit
                | Command::OpenPrompt { .. }
                | Command::CopyClipboard
                | Command::CopyPath
                | Command::CopyLink => true,
                Command::Operate {
                    operator: Operator::Yank | Operator::ClipboardYank,
                    ..
                } => self.modal.mode() == Mode::Normal,
                _ => false,
            };
            if !safe_to_skip {
                self.invalidate_macro_recording();
            }
            return;
        }
        let Some(recording) = &mut self.macros.recording else {
            return;
        };
        if recording.unsupported {
            return;
        }
        recording.bytes = recording.bytes.saturating_add(Macros::text_size(command));
        if recording.bytes > MAX_TEXT || recording.steps.len() >= MAX_STEPS {
            self.macros.recording = None;
            self.modal.set_recording(false);
            self.message = "Macro recording discarded (size limit)".into();
        } else {
            recording.steps.push(Step {
                mode: self.modal.mode(),
                command: command.clone(),
            });
        }
    }

    pub(super) fn record_macro(&mut self, name: Option<char>) {
        if let Some(name) = name {
            if !name.is_ascii_alphabetic()
                || self.modal.mode() != Mode::Normal
                || self.macros.recording.is_some()
            {
                self.message = "Start recording into a letter slot in normal mode".into();
                return;
            }
            let key = name.to_ascii_lowercase();
            let commands = if name.is_ascii_uppercase() {
                self.macros
                    .slots
                    .get(&key)
                    .map_or_else(Vec::new, |old| old.to_vec())
            } else {
                Vec::new()
            };
            let bytes = commands
                .iter()
                .map(|step| Macros::text_size(&step.command))
                .sum();
            self.macros.recording = Some(Recording {
                slot: key,
                steps: commands,
                bytes,
                unsupported: false,
            });
            self.modal.set_recording(true);
        } else if let Some(recording) = self.macros.recording.take() {
            self.modal.set_recording(false);
            if recording.unsupported {
                self.message = "Macro recording discarded (unsupported action)".into();
            } else {
                self.macros
                    .slots
                    .insert(recording.slot, recording.steps.into());
            }
        }
    }

    pub(super) fn play_macro(&mut self, name: char, count: usize) {
        if self.modal.mode() != Mode::Normal {
            self.message = "Macro playback starts in normal mode".into();
            return;
        }
        let Some(key) = (if name == '@' {
            self.macros.last
        } else {
            Some(name.to_ascii_lowercase())
        }) else {
            self.message = "No macro played yet".into();
            return;
        };
        let Some(commands) = self
            .macros
            .slots
            .get(&key)
            .cloned()
            .filter(|slot| !slot.is_empty())
        else {
            self.message = format!("Macro @{key} is empty");
            return;
        };
        if self.macros.stack.contains(&key) {
            self.macros.stopped = true;
            self.message = "Recursive macro playback stopped".into();
            return;
        }
        if self.macros.stack.is_empty() {
            self.macros.last = Some(key);
            self.macros.steps_left = MAX_STEPS;
            self.macros.text_left = MAX_TEXT;
            self.macros.edit_bytes_left = MAX_EDIT_BYTES;
            self.macros.edits_left = MAX_STEPS;
            self.macros.stopped = false;
        }
        self.message.clear();
        self.macros.stack.push(key);
        'play: for _ in 0..count.clamp(1, MAX_COUNT) {
            for step in commands.iter() {
                if self.modal.mode() != step.mode {
                    self.macros.stopped = true;
                    self.message = "Macro playback stopped (editing mode changed)".into();
                    break 'play;
                }
                let effect = self.execute(step.command.clone());
                if self.macros.stopped || !self.message.is_empty() || effect.is_some() {
                    self.macros.stopped = true;
                    if self.message.is_empty() {
                        self.message = "Macro playback stopped (unsupported effect)".into();
                    }
                    break 'play;
                }
            }
            if self.modal.mode() != Mode::Normal {
                break;
            }
        }
        self.macros.stack.pop();
        if self.macros.stack.is_empty()
            && (self.macros.stopped || self.modal.mode() != Mode::Normal)
        {
            let feedback = std::mem::take(&mut self.message);
            self.abort_macro_edit();
            self.message = if feedback.is_empty() {
                "Macro ended outside Normal mode".into()
            } else {
                feedback
            };
        }
    }

    pub(super) fn replaying_macro(&self) -> bool {
        !self.macros.stack.is_empty()
    }

    pub fn recording_macro(&self) -> Option<char> {
        self.macros
            .recording
            .as_ref()
            .map(|recording| recording.slot)
    }
}
