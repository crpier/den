//! Workspace-local sequences of frontend-independent commands.
use super::{
    Effect, SearchRequest, Workspace,
    modal_target::{EditSession, Editor, ModalTarget},
    search::RecordedSearch,
};
use crate::editing::{Command, MAX_COUNT, Mode, Operator};
use std::{collections::BTreeMap, sync::Arc};

const MAX_STEPS: usize = 10_000;
const MAX_TEXT: usize = 4 * 1024 * 1024;
const MAX_EDIT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
enum Step {
    Edit(Mode, Command),
    Search(RecordedSearch),
}

impl Step {
    fn bytes(&self) -> usize {
        match self {
            Self::Edit(_, command) => Macros::text_size(command),
            Self::Search(search) => search.bytes(),
        }
    }
}

// A search can suspend nested playback. Its pending request owns the frames
// until the matching reply arrives; cancellation drops the entire suffix.
pub(super) struct Frame {
    slot: char,
    steps: Arc<[Step]>,
    next: usize,
    remaining: usize,
}

struct Recording {
    slot: char,
    steps: Vec<Step>,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct MacroSlots {
    slots: BTreeMap<char, Arc<[Step]>>,
    last: Option<char>,
}

#[derive(Default)]
pub(super) struct Macros {
    recording: Option<Recording>,
    stack: Vec<Frame>,
    steps_left: usize,
    text_left: usize,
    edit_bytes_left: usize,
    edits_left: usize,
    stopped: bool,
}

impl Macros {
    fn text_size(command: &Command) -> usize {
        match command {
            Command::Insert(text)
            | Command::Search { pattern: text, .. }
            | Command::ReplaceGrapheme { text, .. } => text.len(),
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
            | Command::Lookup(_)
            | Command::DefinitionBack
            | Command::DiffFileJump { .. }
            | Command::MediaJump { .. }
            | Command::ToggleMarkdownVideo
            | Command::FormatDocument
            | Command::GitStage
            | Command::GitStageAll
            | Command::GitStageProject
            | Command::GitBlame { .. }
            | Command::GitBlameFile
            | Command::GitReset
            | Command::GitResetAll
            | Command::PickRegisters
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
            | Command::PiJump { .. }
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
            | Command::RetryCut
            | Command::PutCut
            | Command::ExportCopy(_)
            | Command::RenameReview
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
            | Command::ResumePicker
            | Command::PickProjects
            | Command::PickBookmarks
            | Command::BookmarkCurrent
            | Command::VisitBookmark(_)
            | Command::OpenTerminal
            | Command::HideTerminal
            | Command::StopTerminal
            | Command::RestartTerminal
            | Command::ProjectTerminal
            | Command::ToggleBottomTerminal
            | Command::LazyGit
            | Command::PickGitFiles { .. }
            | Command::PickDocuments
            | Command::ShowHistory
            | Command::ShowUsage
            | Command::ShowMessages
            | Command::ShowHealth(_)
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
        self.charge_step(steps, text, Self::recordable(command), message)
    }

    fn charge_step(
        &mut self,
        steps: usize,
        text: usize,
        supported: bool,
        message: &mut String,
    ) -> bool {
        if self.stopped || steps > self.steps_left || text > self.text_left || !supported {
            self.stopped = true;
            *message = "Macro playback stopped (limit or unsupported command)".into();
            return false;
        }
        self.steps_left -= steps;
        self.text_left -= text;
        true
    }
}

impl Editor<'_> {
    pub(super) fn invalidate_macro_recording(&mut self) {
        self.stop_recording("unsupported action");
    }

    pub(super) fn stop_recording(&mut self, reason: &str) {
        if !self.state.repeating
            && !self.replaying_macro()
            && let Some(recording) = self.state.macros.recording.take()
        {
            self.modal.set_recording(false);
            let slot = recording.slot;
            *self.message = if self.macro_slots.slots.contains_key(&slot) {
                format!("Recording {slot} stopped: {reason}; previous {slot} kept")
            } else {
                format!("Recording {slot} stopped: {reason}")
            };
        }
    }

    pub(super) fn capture_macro_command(&mut self, command: &Command) {
        if self.state.macros.recording.is_none() || self.state.repeating || self.replaying_macro() {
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
                self.stop_recording(match command {
                    _ if command.uses_clipboard_register() => "clipboard action not supported",
                    Command::DiagnosticDetails | Command::DiagnosticJump { .. } => {
                        "diagnostics not supported"
                    }
                    Command::LiveGrep { .. } | Command::GrepWord => "project search not supported",
                    _ => "unsupported action",
                });
            }
            return;
        }
        self.capture_step(Step::Edit(self.modal.mode(), command.clone()));
    }

    pub(super) fn capture_macro_search(&mut self, search: RecordedSearch) {
        if !self.replaying_macro() {
            self.capture_step(Step::Search(search));
        }
    }

    fn capture_step(&mut self, step: Step) {
        let Some(recording) = &mut self.state.macros.recording else {
            return;
        };
        recording.bytes = recording.bytes.saturating_add(step.bytes());
        if recording.bytes > MAX_TEXT || recording.steps.len() >= MAX_STEPS {
            self.stop_recording("size limit");
        } else {
            recording.steps.push(step);
        }
    }

    pub(super) fn record_macro(&mut self, name: Option<char>) {
        if let Some(name) = name {
            if !name.is_ascii_alphabetic()
                || self.modal.mode() != Mode::Normal
                || self.state.macros.recording.is_some()
            {
                *self.message = "Start recording into a letter slot in normal mode".into();
                return;
            }
            let key = name.to_ascii_lowercase();
            let commands = if name.is_ascii_uppercase() {
                self.macro_slots
                    .slots
                    .get(&key)
                    .map_or_else(Vec::new, |old| old.to_vec())
            } else {
                Vec::new()
            };
            let bytes = commands.iter().map(Step::bytes).sum();
            self.state.macros.recording = Some(Recording {
                slot: key,
                steps: commands,
                bytes,
            });
            self.modal.set_recording(true);
        } else if let Some(recording) = self.state.macros.recording.take() {
            self.modal.set_recording(false);
            self.macro_slots
                .slots
                .insert(recording.slot, recording.steps.into());
        }
    }

    pub(super) fn push_macro(&mut self, name: char, count: usize) -> bool {
        if self.modal.mode() != Mode::Normal {
            *self.message = "Macro playback starts in normal mode".into();
            return false;
        }
        let Some(key) = (if name == '@' {
            self.macro_slots.last
        } else {
            Some(name.to_ascii_lowercase())
        }) else {
            *self.message = "No macro played yet".into();
            return false;
        };
        let Some(commands) = self
            .macro_slots
            .slots
            .get(&key)
            .cloned()
            .filter(|slot| !slot.is_empty())
        else {
            *self.message = format!("Macro @{key} is empty");
            return false;
        };
        if self
            .state
            .macros
            .stack
            .iter()
            .any(|frame| frame.slot == key)
        {
            self.state.macros.stopped = true;
            *self.message = "Recursive macro playback stopped".into();
            return false;
        }
        if self.state.macros.stack.is_empty() {
            self.macro_slots.last = Some(key);
            self.state.macros.steps_left = MAX_STEPS;
            self.state.macros.text_left = MAX_TEXT;
            self.state.macros.edit_bytes_left = MAX_EDIT_BYTES;
            self.state.macros.edits_left = MAX_STEPS;
            self.state.macros.stopped = false;
        }
        self.message.clear();
        self.state.macros.stack.push(Frame {
            slot: key,
            steps: commands,
            next: 0,
            remaining: count.clamp(1, MAX_COUNT),
        });
        // A nested @ pushes a frame; only the outer caller drives the loop.
        self.state.macros.stack.len() == 1
    }

    pub(super) fn replaying_macro(&self) -> bool {
        self.state.macros.is_playing()
    }
}

impl Macros {
    pub(super) fn is_playing(&self) -> bool {
        !self.stack.is_empty()
    }

    pub(super) fn recording_slot(&self) -> Option<char> {
        self.recording.as_ref().map(|recording| recording.slot)
    }
}

impl Workspace {
    pub(super) fn invalidate_macro_recording(&mut self) {
        self.stop_recording("unsupported action");
    }

    pub(super) fn stop_recording(&mut self, reason: &str) {
        if self.recording_macro().is_some() {
            self.editor().stop_recording(reason);
        }
    }

    pub(super) fn capture_macro_command(&mut self, command: &Command) {
        if self.recording_macro().is_some() {
            self.editor().capture_macro_command(command);
        }
    }

    pub(super) fn capture_macro_search(&mut self, search: RecordedSearch) {
        self.editor().capture_macro_search(search);
    }

    pub(super) fn play_macro(&mut self, name: char, count: usize) -> Option<Effect> {
        if self.editor().push_macro(name, count) {
            Replay::Workspace(self).run_macro().map(Effect::Search)
        } else {
            None
        }
    }

    pub(super) fn resume_macro(&mut self, stack: Vec<Frame>) -> Option<SearchRequest> {
        self.edit_state.macros.stack = stack;
        let request = Replay::Workspace(self).run_macro();
        self.prepare_active_viewport();
        request
    }

    pub(super) fn replaying_macro(&self) -> bool {
        self.edit_state.macros.is_playing()
    }

    pub fn recording_macro(&self) -> Option<char> {
        self.edit_state.macros.recording_slot()
    }
}

impl ModalTarget {
    pub(super) fn play_macro(&mut self, session: &mut EditSession<'_>, name: char, count: usize) {
        if self.editor(session).push_macro(name, count) {
            Replay::Local(self, session).run_macro();
        }
    }
}

// Playback drives one stack regardless of target. Only a workspace can
// resume a suspended macro after an asynchronous search.
enum Replay<'a, 'session> {
    Workspace(&'a mut Workspace),
    Local(&'a mut ModalTarget, &'a mut EditSession<'session>),
}

impl Replay<'_, '_> {
    fn mode(&self) -> Mode {
        match self {
            Self::Workspace(workspace) => workspace.modal.mode(),
            Self::Local(target, _) => target.modal.mode(),
        }
    }

    fn macros(&mut self) -> &mut Macros {
        match self {
            Self::Workspace(workspace) => &mut workspace.edit_state.macros,
            Self::Local(target, _) => &mut target.state.macros,
        }
    }

    fn message(&mut self) -> &mut String {
        match self {
            Self::Workspace(workspace) => &mut workspace.message,
            Self::Local(target, _) => &mut target.message,
        }
    }

    fn execute_step(&mut self, command: Command) -> Option<Effect> {
        match self {
            Self::Workspace(workspace) => workspace.execute(command),
            Self::Local(target, session) => target.execute(command, session),
        }
    }

    fn charge_search(&mut self, bytes: usize) -> bool {
        match self {
            Self::Workspace(workspace) => {
                workspace
                    .edit_state
                    .macros
                    .charge_step(1, bytes, true, &mut workspace.message)
            }
            Self::Local(target, _) => {
                target
                    .state
                    .macros
                    .charge_step(1, bytes, true, &mut target.message)
            }
        }
    }

    fn replay_search(&mut self, search: RecordedSearch) -> Option<Effect> {
        match self {
            Self::Workspace(workspace) => workspace.replay_search(search),
            Self::Local(target, session) => target.editor(session).replay_search(search),
        }
    }

    fn cancel_search(&mut self) {
        match self {
            Self::Workspace(workspace) => workspace.cancel_search(),
            Self::Local(target, _) => target.cancel_search(),
        }
    }

    fn abort_macro_edit(&mut self) {
        match self {
            Self::Workspace(workspace) => workspace.editor().abort_macro_edit(),
            Self::Local(target, session) => target.editor(session).abort_macro_edit(),
        }
    }

    fn run_macro(&mut self) -> Option<SearchRequest> {
        loop {
            let normal = self.mode() == Mode::Normal;
            let Some(frame) = self.macros().stack.last_mut() else {
                break;
            };
            if frame.next == frame.steps.len() {
                frame.remaining -= 1;
                if frame.remaining == 0 || !normal {
                    self.macros().stack.pop();
                    continue;
                }
                frame.next = 0;
            }
            let step = frame.steps[frame.next].clone();
            frame.next += 1;
            let effect = match step {
                Step::Edit(mode, command) if mode == self.mode() => self.execute_step(command),
                Step::Edit(..) => {
                    *self.message() = "Macro playback stopped (editing mode changed)".into();
                    break;
                }
                Step::Search(search) => {
                    if !self.charge_search(search.bytes()) {
                        break;
                    }
                    self.replay_search(search)
                }
            };
            if self.macros().stopped || !self.message().is_empty() {
                break;
            }
            if let Some(effect) = effect {
                if let Effect::Search(request) = effect
                    && let Self::Workspace(workspace) = self
                {
                    workspace
                        .view
                        .search
                        .suspend_macro(std::mem::take(&mut workspace.edit_state.macros.stack));
                    return Some(request);
                }
                self.cancel_search();
                *self.message() = "Macro playback stopped (unsupported effect)".into();
                break;
            }
        }
        if !self.macros().stack.is_empty() || self.mode() != Mode::Normal {
            self.macros().stack.clear();
            let feedback = std::mem::take(self.message());
            self.abort_macro_edit();
            *self.message() = if feedback.is_empty() {
                "Macro ended outside Normal mode".into()
            } else {
                feedback
            };
        }
        None
    }
}
