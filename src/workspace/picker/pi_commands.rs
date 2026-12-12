//! A transient chooser for the attached session, not a file-picker trail entry.
use super::{AtomicBool, Candidate, Effect, Picker, Source, Target, Workspace, filter};

pub(super) struct List {
    epoch: u64,
    pub(super) notice: Option<String>,
}

impl Workspace {
    pub(in crate::workspace) fn start_pi_commands_picker(&mut self, epoch: u64) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::PiCommands);
        picker.pi_commands = Some(List {
            epoch,
            notice: None,
        });
        self.picker = Some(picker);
        self.update_pi_commands_picker();
    }

    pub(super) fn refresh_pi_commands_picker(&mut self) -> Option<Effect> {
        let current = self.pi_command_epoch();
        let epoch = self.picker.as_ref()?.pi_commands.as_ref()?.epoch;
        let request = (current == Some(epoch))
            .then(|| self.refresh_pi_commands())
            .flatten();
        let notice = if current == Some(epoch) {
            self.pi_command_notice()
        } else {
            Some("Pi session changed")
        };
        let notice = notice.map(str::to_owned);
        self.picker.as_mut()?.pi_commands.as_mut()?.notice = notice;
        request.map(Effect::Pi)
    }

    pub(in crate::workspace) fn update_pi_commands_picker(&mut self) {
        let mut current = self.picker.as_ref();
        let epoch = loop {
            let Some(picker) = current else { return };
            if let Some(list) = &picker.pi_commands {
                break list.epoch;
            }
            current = picker
                .keymap_scope
                .as_ref()
                .and_then(|scope| scope.previous.as_deref());
        };
        let (candidates, notice) = if self.pi_command_epoch() == Some(epoch) {
            (
                self.pi_command_rows()
                    .map(|row| Candidate {
                        label: row.label.into(),
                        target: Target::PiCommand {
                            epoch,
                            label: row.label.into(),
                            kind: row.kind,
                            detail: row.detail.into(),
                        },
                    })
                    .collect(),
                self.pi_command_notice().map(str::to_owned),
            )
        } else {
            (
                Vec::new(),
                Some("Pi session changed; reopen commands".into()),
            )
        };
        let mut current = self.picker.as_mut();
        while let Some(picker) = current {
            let Some(list) = &mut picker.pi_commands else {
                current = picker.previous_picker_mut();
                continue;
            };
            list.notice = notice;
            let selected = picker.label(picker.selection()).map(str::to_owned);
            let offset = picker.selected.saturating_sub(picker.first_visible);
            picker.cancel(); // Ignore filter results for the superseded candidate array.
            picker.acceptance = None;
            picker.results_visible = true;
            match filter(
                &candidates,
                picker.query(),
                picker.mode,
                &AtomicBool::new(false),
            ) {
                Ok(matches) => {
                    picker.matches = matches;
                    picker.error = None;
                }
                Err(error) => {
                    picker.matches.clear();
                    picker.error = Some(error);
                }
            }
            picker.selected = selected
                .and_then(|label| {
                    picker
                        .matches
                        .iter()
                        .position(|&i| candidates[i].label == label)
                })
                .unwrap_or(0);
            picker.first_visible = picker.selected.saturating_sub(offset);
            picker.candidates = Some(candidates.into());
            return;
        }
    }
}
