//! Local register snapshots for the shared picker. Neither listing nor preview
//! asks a frontend to read the system clipboard.
use super::{Action, Candidate, Effect, Input, Picker, Source, Target, Workspace};
use crate::{
    editing::{
        Command,
        registers::{RegisterName, RegisterValue, Registers},
    },
    workspace::lookups::Origin,
};
use std::sync::Arc;

pub(in crate::workspace) struct Entry {
    pub(super) letter: char,
    pub(super) value: RegisterValue,
    name: RegisterName,
    origin: Origin,
}

fn candidates(registers: &Registers, origin: Origin) -> Arc<[Candidate]> {
    ['"']
        .into_iter()
        .chain('0'..='9')
        .chain(['-'])
        .chain('a'..='z')
        .filter_map(|letter| {
            let name = RegisterName::parse(letter)?;
            let value = registers.get(Some(name))?.clone();
            Some(Candidate {
                label: excerpt(letter, value.text()),
                target: Target::Register(Entry {
                    letter,
                    value,
                    name,
                    origin,
                }),
            })
        })
        .collect()
}

fn excerpt(letter: char, text: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut label = format!("[{letter}] ");
    for (index, ch) in text.chars().enumerate() {
        if index == MAX_CHARS {
            label.push('…');
            break;
        }
        match ch {
            '\n' => label.push_str("\\n"),
            '\r' => label.push_str("\\r"),
            '\t' => label.push_str("\\t"),
            ch if ch.is_control() => label.push('�'),
            ch => label.push(ch),
        }
    }
    label
}

impl Picker {
    pub(crate) fn register_controls(&self, width: u16) -> Option<String> {
        if self.source != Source::Registers {
            return None;
        }
        let enter = self.actions().primary_key(Action::Accept)?;
        let clear = self.actions().primary_key(Action::ClearRegister)?;
        Some(match width {
            45.. => format!("{enter} put · {clear} clear · Esc then sk help"),
            27.. => format!("{enter} put · {clear} clear"),
            23.. => format!("{enter} put · ^D clear"),
            12.. => "^D clear".into(),
            _ => String::new(),
        })
    }
}

impl Workspace {
    pub(in crate::workspace) fn start_registers_picker(&mut self) {
        self.picker = Some(Picker::with_candidates(
            Source::Registers,
            candidates(&self.registers, self.lookup_origin()),
        ));
    }

    pub(super) fn put_picker_register(&mut self, entry: &Entry) -> Option<Effect> {
        if entry.origin != self.lookup_origin() {
            self.message = "The put destination changed; reopen :registers".into();
            return None;
        }
        if self.registers.get(Some(entry.name)) != Some(&entry.value) {
            self.message = "Register changed; reopen :registers to refresh".into();
            return None;
        }
        self.execute(Command::Put {
            register: Some(entry.name),
            before: false,
            leave_after: false,
            count: 1,
        })
    }

    pub(super) fn clear_picker_register(&mut self, input: &Input) -> Option<Effect> {
        let picker = self.picker.as_mut()?;
        let Target::Register(entry) = picker.target(picker.selection())? else {
            return None;
        };
        if self.registers.get(Some(entry.name)) != Some(&entry.value) {
            picker.error = Some("Register changed; reopen :registers to refresh".into());
            return None;
        }
        let origin = entry.origin;
        self.registers.remove(entry.name);
        picker.candidates = Some(candidates(&self.registers, origin));
        let effect = picker.refresh();
        self.record_usage_key("Registers", input);
        effect
    }
}
