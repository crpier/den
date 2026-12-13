//! Modal navigation over the visible Pi projection, not its native history state.
use super::{Document, Effect, PiRequest, State, Workspace};
use crate::{
    document::{
        generated_text::GeneratedText,
        rendered_markdown::{PiBlock, PiEntryKind, PiTone, PiToolDetail},
    },
    editing::{PiJumpKind, panes::PiHistoryAction},
    workspace::picker::{Picker, pi_conversation::Passage},
};

impl Workspace {
    pub(in crate::workspace) fn jump_pi_message(
        &mut self,
        kind: PiJumpKind,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        if !self.document.is_pi() {
            return None;
        }
        let kind = match kind {
            PiJumpKind::Prompt => PiEntryKind::User,
            PiJumpKind::Reply => PiEntryKind::Assistant,
            PiJumpKind::Error => PiEntryKind::Error,
        };
        self.jump_pi_entry(kind, backward, count)
    }

    pub(in crate::workspace) fn jump_pi_tool(
        &mut self,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        self.jump_pi_entry(PiEntryKind::Tool, backward, count)
    }

    fn jump_pi_entry(&mut self, kind: PiEntryKind, backward: bool, count: usize) -> Option<Effect> {
        let entries = &self.document.rendered_markdown()?.pi_entries;
        // A caret anywhere on the label is already at that stop.
        let line = self.document.line_start(self.cursor_line());
        let mut remaining = count.max(1);
        let mut visit = |entry: &crate::document::rendered_markdown::PiEntry| {
            if entry.kind != kind {
                return None;
            }
            remaining -= 1;
            (remaining == 0).then_some(entry.offset)
        };
        let target = if backward {
            let end = entries.partition_point(|entry| entry.offset < line);
            entries[..end].iter().rev().find_map(&mut visit)
        } else {
            let start = entries.partition_point(|entry| entry.offset <= line);
            entries[start..].iter().find_map(&mut visit)
        };
        if let Some(offset) = target {
            self.land_on_pi_entry(offset);
        } else if kind == PiEntryKind::User {
            return self.jump_pi_prompt_boundary(backward, remaining);
        } else {
            let direction = if backward { "previous" } else { "next" };
            let label = match kind {
                PiEntryKind::User => "Pi prompt",
                PiEntryKind::Assistant => "Pi reply",
                PiEntryKind::Tool => "visible Pi tool call",
                PiEntryKind::Error => "visible Pi error",
                PiEntryKind::Compaction => "Pi compaction",
            };
            self.message = format!("No {direction} {label}");
        }
        None
    }

    fn land_on_pi_entry(&mut self, offset: usize) {
        self.message.clear();
        self.view.pi_reading = true;
        let origin = self.current_location();
        self.land_at(offset);
        self.record_jump(origin);
    }

    pub(in crate::workspace) fn go_to_pi_tail(&mut self) {
        if self.pi_history_focused() {
            self.pi_history_command(PiHistoryAction::Live);
        } else {
            self.cancel_pi_history_read();
        }
        if self.document.is_pi() && !self.pi_history_focused() {
            self.message.clear();
            self.view.pi_reading = false;
            self.land_at(self.document.line_end(self.document.line_count() - 1));
        }
    }

    pub(super) fn find_pi_exchange(&mut self) {
        if !self.document.is_pi() && !self.show_pi_transcript() {
            return;
        }
        let Some(picker) = Picker::pi_conversation(self.lookup_origin(), &self.document) else {
            self.message = "No messages in this Pi transcript".into();
            return;
        };
        self.message.clear();
        self.picker = Some(picker);
    }

    pub(in crate::workspace) fn accept_pi_exchange(&mut self, passage: &Passage) {
        if self.lookup_origin() == passage.origin {
            let offset = self.document.rendered_markdown().and_then(|reader| {
                reader
                    .pi_passages()
                    .find_map(|(entry, _)| (entry.key == passage.message).then_some(entry.offset))
            });
            if let Some(offset) = offset {
                self.land_on_pi_entry(offset);
                return;
            }
        }
        self.message = "Pi transcript changed; reopen the conversation picker".into();
    }

    fn pi_block_under_caret(&self) -> Option<PiBlock> {
        self.document
            .rendered_markdown()?
            .pi_block_at(self.document.line_start(self.cursor_line()))
    }

    pub(in crate::workspace) fn pi_fold_key_at_caret(&self) -> Option<u64> {
        let key = match self.pi_block_under_caret()? {
            PiBlock::Tool { key, .. }
            | PiBlock::Summary(key)
            | PiBlock::Thinking(key)
            | PiBlock::Compaction(key) => key,
            _ => return None,
        };
        // A tool that exposes no fold should not send a fold request.
        self.document
            .rendered_markdown()?
            .pi_folds
            .iter()
            .any(|&(_, candidate)| candidate == key)
            .then_some(key)
    }

    pub(super) fn toggle_pi_thinking(&mut self) -> Option<Effect> {
        if self.pi_history_focused() {
            self.change_pi_history_display(
                crate::workspace::pi::transcript::SavedDisplay::Thinking,
            );
            return None;
        }
        if matches!(
            self.pi.state,
            State::Disconnected | State::Closing | State::Switching
        ) {
            self.message = "Attach a Pi session to change thinking visibility".into();
            return None;
        }
        Some(Effect::Pi(PiRequest::ToggleThinking))
    }

    pub(in crate::workspace) fn open_pi_tool_result(&mut self) -> bool {
        let key = match self.pi_block_under_caret() {
            Some(PiBlock::Tool { key, .. }) => key,
            Some(PiBlock::Summary(_)) => {
                self.message = "Enter reveals hidden calls · K inspects an individual call".into();
                return true;
            }
            _ => return false,
        };
        let Some(detail) = self
            .document
            .rendered_markdown()
            .and_then(|reader| reader.pi_details.get(&key))
            .filter(|detail| detail.result.is_some() || detail.diff.is_some())
        else {
            self.message = "Pi has not reported any result content for this call".into();
            return true;
        };
        let report = Document::from_generated_text("Pi tool result", tool_snapshot(detail));
        let id = if let Some(id) = self
            .pi
            .result
            .filter(|&id| self.document_by_id(id).is_some())
        {
            self.replace_reader(id, report);
            id
        } else {
            self.register_open_document(report, false).0
        };
        self.pi.result = Some(id);
        self.view.pi_reading = true;
        self.switch_window_buffer(id);
        self.view.top_line = 0;
        self.view.wrap_top = None;
        self.land_at(0);
        self.message.clear();
        true
    }
}

fn tool_snapshot(detail: &PiToolDetail) -> GeneratedText {
    use PiTone::*;
    let mut report = GeneratedText::default();
    let (title, tone) = match &detail.result {
        Some(result) if result.error => ("Pi tool error", Trouble),
        Some(_) => ("Pi tool output", Tool),
        None => ("Pi tool result", Tool),
    };
    report.push(title, tone);
    report.line(" · Snapshot", Muted);
    report.line("", Plain);

    if let Some(result) = &detail.result {
        let mut notices = result.notices().peekable();
        if notices.peek().is_some() {
            for notice in notices {
                report.line(notice, Notice);
            }
            report.line("", Plain);
        }
        report.line("Received text", Field);
        let (body, tone) = if result.text.is_empty() {
            ("(No text returned.)".into(), Muted)
        } else if detail
            .diff
            .as_ref()
            .is_some_and(|diff| diff.text == result.text)
        {
            ("Same text as the diff excerpt below.".into(), Muted)
        } else {
            (literal_tool_text(&result.text), Plain)
        };
        report.push(&body, tone);
        if detail.diff.is_some() {
            if !body.ends_with('\n') {
                report.line("", Plain);
            }
            report.line("", Plain);
        }
    }

    if let Some(diff) = &detail.diff {
        report.line("Pi-reported diff", Tool);
        report.line("Not checked against disk.", Muted);
        if diff.partial {
            report.line("Partial diff from Pi.", Notice);
        }
        if diff.clipped {
            report.line("Diff clipped by Den's size limit.", Notice);
        }
        report.line("", Plain);
        if diff.text.is_empty() {
            report.push("(No diff text available.)", Muted);
        } else {
            for line in literal_tool_text(&diff.text).split_inclusive('\n') {
                let tone = if line.starts_with('+') {
                    Addition
                } else if line.starts_with('-') {
                    Deletion
                } else {
                    Plain
                };
                if tone == Plain {
                    report.push(line, Plain);
                } else {
                    // Keep the content at ordinary contrast in long diff excerpts.
                    let (marker, text) = line.split_at(1);
                    report.push(marker, tone);
                    report.push(text, Plain);
                }
            }
        }
    }
    report
}

fn literal_tool_text(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' | '\t' => ch,
            ch if ch.is_control() => '�',
            ch => ch,
        })
        .collect()
}

#[cfg(test)]
mod tests;
