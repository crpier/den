//! Register names and editor-local text registers. No system clipboard state.
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterName(char);

impl RegisterName {
    pub const CLIPBOARD: Self = Self('+');

    pub fn parse(name: char) -> Option<Self> {
        matches!(name, '"' | '_' | '+' | 'a'..='z' | 'A'..='Z' | '0'..='9' | '-')
            .then_some(Self(name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterKind {
    Characterwise,
    Linewise,
    Blockwise,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterValue {
    text: Arc<str>,
    kind: RegisterKind,
}

impl RegisterValue {
    pub fn new(text: &str, kind: RegisterKind) -> Self {
        // Register newlines are logical LF; put adapts them to the destination.
        let mut text = text.replace("\r\n", "\n");
        if kind == RegisterKind::Linewise && !text.ends_with('\n') {
            text.push('\n');
        }
        Self {
            text: text.into(),
            kind,
        }
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn kind(&self) -> RegisterKind {
        self.kind
    }
    fn append(&self, next: &Self) -> Self {
        // As in Vim, append concatenates text and adopts the appended value's
        // shape; it does not add a separator before a linewise appended value.
        let separator = if next.kind == RegisterKind::Blockwise && !self.text.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        Self::new(&format!("{}{separator}{}", self.text, next.text), next.kind)
    }
}

#[derive(Default)]
pub struct Registers {
    values: BTreeMap<char, RegisterValue>,
}

impl Registers {
    pub fn get(&self, name: Option<RegisterName>) -> Option<&RegisterValue> {
        let name = name.map_or('"', |name| name.0.to_ascii_lowercase());
        self.values.get(&name)
    }

    /// Yanks update 0; small deletes update -; linewise/multiline deletes rotate
    /// 1..9. An explicitly named destination bypasses these automatic slots.
    /// Local writes other than the black hole also update the unnamed register.
    /// The workspace handles clipboard writes separately. Undo does not undo
    /// register writes, and put does not write any register.
    pub fn write(&mut self, name: Option<RegisterName>, mut value: RegisterValue, yank: bool) {
        let name = name.map_or('"', |name| name.0);
        if matches!(name, '_' | '+') {
            return;
        }
        if name == '"' {
            if yank {
                self.values.insert('0', value.clone());
            } else if value.kind != RegisterKind::Characterwise || value.text.contains('\n') {
                for n in (2..=9).rev() {
                    let previous = char::from(b'0' + n - 1);
                    let current = char::from(b'0' + n);
                    if let Some(value) = self.values.get(&previous).cloned() {
                        self.values.insert(current, value);
                    } else {
                        self.values.remove(&current);
                    }
                }
                self.values.insert('1', value.clone());
            } else {
                self.values.insert('-', value.clone());
            }
        } else {
            let key = name.to_ascii_lowercase();
            if name.is_ascii_uppercase()
                && let Some(previous) = self.values.get(&key)
            {
                value = previous.append(&value);
            }
            self.values.insert(key, value.clone());
        }
        self.values.insert('"', value);
    }
}
