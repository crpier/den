//! Normalize recognized input without retaining command operands or typed text.
use super::{Command, Input, Modal, Mode, SelectionKind};
use std::{collections::BTreeSet, sync::OnceLock};

pub(crate) const EX_NAMES: &[&str] = &[
    "w",
    "write",
    "e",
    "edit",
    "e!",
    "edit!",
    "render",
    "history",
    "usage",
    "health",
    "messages",
    "noh",
    "nohlsearch",
    "files",
    "buffers",
    "registers",
    "reg",
    "coverage",
    "qswap",
    "qolder",
    "qnewer",
    "compare",
    "recreate",
    "nest",
    "nestnew",
    "nestprompt",
    "nestedit",
    "nestcancel",
    "nestbranches",
    "nestfork",
    "nestforkcancel",
    "nestforkretry",
    "nestforkquote",
    "pi",
    "piprompt",
    "picommands",
    "piqueue",
    "pihistory",
    "pistash",
    "pipaste",
    "piattach",
    "pitools",
    "pifind",
    "pithinkingview",
    "pimodel",
    "pimodelnext",
    "pithinking",
    "pithinkingnext",
    "pinew",
    "pisessions",
    "pisession",
    "piname",
    "piabort",
    "piclose",
    "picompact",
    "gitdiff",
    "gitdiffall",
    "gitdiffrefresh",
    "diffbase",
    "diffours",
    "difftheirs",
    "project",
    "project!",
    "nearback",
    "copy",
    "copypath",
    "copyfile",
    "retrycut",
    "putcut",
    "renamereview",
    "copylink",
    "blame",
    "gitblame",
    "Git blame",
    "paste",
    "q",
    "quit",
    "q!",
    "quit!",
    "qa",
    "qall",
    "qa!",
    "qall!",
    "wq",
    "x",
    "xit",
    "terminal",
    "term",
    "hide",
    "stop",
    "restart",
    "bd",
    "bdelete",
    "bd!",
    "bdelete!",
    "tabnew",
    "tabedit",
    "tabclose",
    "explore",
    "exploreleft",
    "s",
    "sp",
    "split",
    "vs",
    "vsplit",
    "new",
    "vnew",
    "bn",
    "bnext",
    "bp",
    "bprevious",
    "clo",
    "close",
    "close!",
    "on",
    "only",
    "only!",
];

pub(crate) fn key_name(input: &Input) -> Option<String> {
    Some(match input {
        Input::Char(' ') => "<Space>".into(),
        Input::Char(ch) if ch.is_ascii_graphic() => ch.to_string(),
        Input::Control(' ') => "<C-Space>".into(),
        Input::Control(ch) if ch.is_ascii_graphic() => format!("<C-{ch}>"),
        Input::Escape => "<Esc>".into(),
        Input::Enter => "<Enter>".into(),
        Input::Backspace => "<BS>".into(),
        Input::Delete => "<Del>".into(),
        Input::Left => "<Left>".into(),
        Input::Right => "<Right>".into(),
        Input::Up => "<Up>".into(),
        Input::Down => "<Down>".into(),
        Input::Home => "<Home>".into(),
        Input::End => "<End>".into(),
        Input::Tab => "<Tab>".into(),
        Input::Paste(_) => "<Paste>".into(),
        _ => return None,
    })
}

impl Modal {
    pub(crate) fn handle_audited(&mut self, input: Input) -> (Option<Command>, Option<String>) {
        let mut keys = std::mem::take(&mut self.usage_prefix);
        let reset = matches!(input, Input::Escape | Input::Control('c' | 's'))
            || self.mode == Mode::Normal && matches!(input, Input::Control('/' | '_'));
        if reset || self.pending_leader && self.leader_key(&input).is_none() {
            // An unbound continuation still runs as ordinary modal input.
            keys.clear();
        }
        let label = match &input {
            Input::Char(_) if self.mode == Mode::Insert => None,
            _ if reset => key_name(&input),
            _ if self.pending_register => None,
            Input::Char('"')
                if !self.pending_g
                    && self.operator.is_none()
                    && !self.has_usage_prefix()
                    && self.mode != Mode::Insert =>
            {
                None
            }
            Input::Char('@') if self.pending_macro == Some(false) => Some("@".into()),
            Input::Char(ch) if self.pending_macro == Some(true) && ch.is_ascii_uppercase() => {
                Some("{append}".into())
            }
            _ if self.pending_macro.is_some() => Some("{slot}".into()),
            Input::Char(_) if self.pending_find.is_some() || self.pending_replace => {
                Some("{char}".into())
            }
            Input::Char(_)
                if self.pending_extra.is_some_and(|extra| {
                    !matches!(
                        extra,
                        super::PendingExtra::Quit
                            | super::PendingExtra::Shift(_)
                            | super::PendingExtra::Comment
                            | super::PendingExtra::Lookup
                            | super::PendingExtra::WindowOption(_)
                    )
                }) =>
            {
                Some("{pair}".into())
            }
            Input::Char(digit @ '0'..='9')
                if self.mode != Mode::Insert
                    && (self.pending_pane.is_some() || *digit != '0' || self.count.is_some()) =>
            {
                None
            }
            _ => key_name(&input),
        };
        let cancel = self.mode == Mode::Normal && input == Input::Control('c');
        let mode = match self.mode {
            Mode::Normal => "Normal",
            Mode::Visual(_) => "Visual",
            Mode::Insert => "Insert",
            Mode::Command => "Command",
        };
        let result = self.handle(input);
        if let Some(label) = &label {
            keys.push_str(label);
        }
        if result.is_none() && self.has_usage_prefix() && keys.len() <= 32 {
            self.usage_prefix = keys;
            return (result, None);
        }
        let recognized = label.is_some()
            && (cancel
                || match &result {
                    Some(Command::Message(message)) => message == "No character find to repeat",
                    Some(_) => true,
                    None => false,
                });
        (result, recognized.then(|| format!("{mode} {keys}")))
    }

    pub(super) fn has_usage_prefix(&self) -> bool {
        self.operator.is_some()
            || self.pending_g
            || self.pending_leader
            || self.pending_diagnostic_jump.is_some()
            || self.pending_scroll
            || self.pending_picker.is_some()
            || self.pending_pane.is_some()
            || self.pending_macro.is_some()
            || self.pending_object.is_some()
            || self.pending_extra.is_some()
            || self.pending_find.is_some()
            || self.pending_replace
    }
}

pub(crate) fn inventory() -> &'static BTreeSet<String> {
    static AVAILABLE: OnceLock<BTreeSet<String>> = OnceLock::new();
    AVAILABLE.get_or_init(|| {
        let mut ids: BTreeSet<_> = EX_NAMES.iter().map(|name| format!(":{name}")).collect();
        let inputs: Vec<_> = (' '..='~')
            .map(Input::Char)
            .chain(
                ('!'..='~')
                    .filter(|ch| !ch.is_ascii_uppercase())
                    .map(Input::Control),
            )
            .chain([
                Input::Escape,
                Input::Enter,
                Input::Backspace,
                Input::Delete,
                Input::Left,
                Input::Right,
                Input::Up,
                Input::Down,
                Input::Home,
                Input::End,
                Input::Tab,
                Input::Paste(String::new()),
            ])
            .collect();
        // Walk the modal parser's finite binding prefixes from each mode. Counts,
        // registers and operand values do not produce additional catalog entries.
        for (mode, recording) in [
            (Mode::Normal, false),
            (Mode::Normal, true),
            (Mode::Insert, false),
            (Mode::Visual(SelectionKind::Characterwise), false),
            (Mode::Visual(SelectionKind::Blockwise), false),
        ] {
            let mut stack = vec![Modal {
                mode,
                recording,
                last_find: Some(('x', false, false)),
                ..Modal::default()
            }];
            let mut visited = BTreeSet::new();
            while let Some(modal) = stack.pop() {
                for input in &inputs {
                    let mut next = modal.clone();
                    let (_, id) = next.handle_audited(input.clone());
                    if let Some(id) = id {
                        ids.insert(id);
                    } else if !next.usage_prefix.is_empty()
                        && next.usage_prefix.len() <= 24
                        && visited.insert(next.usage_prefix.clone())
                    {
                        stack.push(next);
                    }
                }
            }
        }
        ids
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leader_inventory_contains_only_current_bindings() {
        let mut expected = BTreeSet::new();
        expected.extend(
            [
                "d", "e", "E", "lg", "xs", "xp", "xe", "xr", "xv", "xu", "nb", "nf",
            ]
            .map(|tail| format!("Normal <Space>{tail}")),
        );
        expected.extend(
            "pi/tTfmMhHnNsSquacCzvoB"
                .chars()
                .map(|tail| format!("Normal <Space><Space>{tail}")),
        );
        expected.extend(
            ["xv", "xu", "na", "nf", "y", "<Space>a"].map(|tail| format!("Visual <Space>{tail}")),
        );
        let available = inventory();
        let leader_keys = available
            .iter()
            .filter(|id| {
                (id.starts_with("Normal <Space>") || id.starts_with("Visual <Space>"))
                    && !id.starts_with("Normal <Space>y")
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(leader_keys, expected);
        for mapping in [
            "su",
            "sU",
            "gd",
            "gD",
            "gA",
            "gm",
            "Sp",
            "SP",
            "Sf",
            "SF",
            "<Space>yiw",
        ] {
            assert!(
                available.contains(&format!("Normal {mapping}")),
                "{mapping}"
            );
        }
        assert!(!available.contains("Normal S{pair}"));
        assert!(available.contains("Visual S{pair}"));
    }
}
