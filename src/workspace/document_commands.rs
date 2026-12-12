//! Document commands depend on both the open item and the window showing it.
use super::{DocumentId, Workspace, panes::open_item::Editing};
use crate::editing::{Command, Operator};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DocumentCommandTarget {
    Item(DocumentId),
    Changes,
    Snapshot,
    HunkReader,
    Quickfix,
    PiQueue,
}

impl DocumentCommandTarget {
    pub(super) fn is_comparison_text(self) -> bool {
        matches!(self, Self::Changes | Self::Snapshot | Self::HunkReader)
    }
}

impl Workspace {
    /// Resolve the target behind a colon prompt. This is separate from the
    /// keystroke owner: the prompt owns input, not the command's destination.
    pub(super) fn document_command_target(&self) -> DocumentCommandTarget {
        use DocumentCommandTarget::*;
        if self.quickfix_focused() {
            Quickfix
        } else if self.pi_queue_focused() {
            PiQueue
        } else if self.comparison_hunk_focused() {
            HunkReader
        } else if let Some(viewer) = self.diff_viewer(self.active_pane()) {
            if viewer.tree_focus {
                Changes
            } else if viewer.editable {
                Item(self.active_document_id())
            } else {
                Snapshot
            }
        } else {
            Item(self.active_document_id())
        }
    }

    /// The detached text handlers and Explorer keep their own command rules.
    /// This gate applies to commands routed through the resident buffer.
    pub(super) fn route_read_only_command(&mut self, command: &Command) -> bool {
        let item = self
            .open_item(self.active_document_id())
            .expect("active item has a document");
        let (terminal, reason) = match item.editing() {
            Editing::Terminal => (true, "Terminal output is read-only"),
            Editing::ReadOnly(reason) => (false, reason),
            Editing::Ordinary | Editing::Explorer => return true,
        };
        if terminal && self.terminal_inspection_insert(command) {
            return false;
        }
        use Command::*;
        match command {
            Counted { command, .. } => self.route_read_only_command(command),
            Reload {
                discard_edits: false,
            } if self.document.web_snapshot_url().is_some() => true,
            SoftWrap(_) | TodoJump { .. } if !terminal => true,
            PiJump { .. } => self.document.is_pi(),
            GitJump { .. } => self.document.rendered_markdown().is_some_and(|reader| {
                matches!(
                    reader.source,
                    crate::document::rendered_markdown::Source::Local(_)
                )
            }),
            HeadingJump { .. }
            | PickMarkdownHeadings
            | MediaJump { .. }
            | ToggleMarkdownVideo
            | Lookup(crate::editing::LookupKind::Hover) => {
                self.document.rendered_markdown().is_some()
            }
            Move(_)
            | ScrollPage { .. }
            | ScrollTo { .. }
            | ToggleVisual(_)
            | CancelSelection
            | SwapSelectionEnds
            | Reselect
            | SelectObject { .. }
            | OpenPrompt { .. }
            | Search { .. }
            | SearchSelection
            | SearchWord { .. }
            | RepeatSearch { .. }
            | ClearSearchHighlight
            | TraverseJumps { .. }
            | NearbyBack
            | Pane(_)
            | Quit { .. }
            | QuitAll { .. }
            | CloseBuffer { .. }
            | Message(_)
            | ShowUsage
            | ShowMessages
            | ShowHealth(_)
            | ShowCwd
            | RecordMacro(_)
            | PlayMacro { .. }
            | RepeatEx
            | CopyClipboard
            | RetryCut
            | ExportCopy(_)
            | CopyLink
            | PickDocuments
            | PickGitFiles { .. }
            | PickRecentFiles
            | ResumePicker
            | PickProjects
            | PickBookmarks
            | PickRegisters
            | VisitBookmark(_)
            | PickFilesystem
            | PickChangedFiles
            | PickBranches
            | PickTodos
            | PickKeybindings
            | PickQuickfix
            | QuickfixJump { .. }
            | QuickfixEdge { .. }
            | LiveGrep { .. }
            | GrepWord
            | OpenTerminal
            | HideTerminal
            | StopTerminal
            | RestartTerminal
            | ProjectTerminal
            | ToggleBottomTerminal
            | LazyGit
            | ProjectRoot(_)
            | AutoProjectRoot
            | Operate {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            }
            | ApplySelection {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            } => true,
            _ => {
                self.message = reason.into();
                false
            }
        }
    }
}
