//! Read-only excerpts for the history explorer. Never visit a revision just to
//! preview it: that also changes the preferred redo branch and mapped views.
use super::{Change, Document, Rope};

pub(crate) struct HistoryPreview {
    pub from: usize,
    pub removed: String,
    pub added: String,
}

fn excerpt(mut chars: impl Iterator<Item = char>) -> String {
    let mut text: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

impl Document {
    pub(crate) fn history_excerpt(&self, id: usize) -> String {
        let Some(node) = self.history.get(id) else {
            return String::new();
        };
        // Insert mode usually records one splice per keystroke.
        let inserted = node
            .changes
            .iter()
            .take(160)
            .flat_map(|c| c.inserted.chars());
        let mut text = excerpt(inserted);
        if text.is_empty()
            && let Some(change) = node.changes.first()
        {
            text = format!("−{}", excerpt(change.removed.chars()));
        }
        text
    }

    pub(crate) fn history_preview(&self, selected: usize) -> Option<HistoryPreview> {
        let node = self.history.get(selected)?;
        // For the current row, show the edit that created it. Otherwise show
        // what visiting the selected revision would change, even across forks.
        let current = selected == self.current;
        let target = if current { node.parent } else { selected };
        let mut preview = Preview::new(self.snapshot());
        let (mut from, mut to) = (self.current, target);
        let mut down = Vec::new();
        while from != to {
            if from > to {
                for change in self.history[from].changes.iter().rev() {
                    preview.apply(change, true)?;
                }
                from = self.history[from].parent;
            } else {
                if down.len() >= MAX_CHANGES {
                    return None;
                }
                down.push(to);
                to = self.history[to].parent;
            }
        }
        for id in down.into_iter().rev() {
            for change in &self.history[id].changes {
                preview.apply(change, false)?;
            }
        }
        // A whole-document replacement can have a long unchanged lead-in.
        // Leave a little context but keep the differing text in the excerpt.
        let before = preview.changed_text(&self.text);
        let after = preview.changed_text(&preview.text);
        let common = before
            .chars()
            .zip(after.chars())
            .take(8192)
            .take_while(|(a, b)| a == b)
            .count();
        let skip = common.saturating_sub(12);
        let mut removed = excerpt(before.chars().skip(skip));
        let mut added = excerpt(after.chars().skip(skip));
        if current {
            std::mem::swap(&mut removed, &mut added);
        }
        Some(HistoryPreview {
            from: if current { target } else { self.current },
            removed,
            added,
        })
    }
}

const MAX_CHANGES: usize = 512;

struct Preview {
    text: Rope,
    prefix: usize,
    suffix: usize,
    changes_left: usize,
    bytes_left: usize,
}

impl Preview {
    fn new(text: Rope) -> Self {
        Self {
            prefix: text.byte_len(),
            suffix: text.byte_len(),
            text,
            changes_left: MAX_CHANGES,
            bytes_left: 256 * 1024,
        }
    }

    fn apply(&mut self, change: &Change, reverse: bool) -> Option<()> {
        let (old, new) = if reverse {
            (&change.inserted, &change.removed)
        } else {
            (&change.removed, &change.inserted)
        };
        self.changes_left = self.changes_left.checked_sub(1)?;
        self.bytes_left = self.bytes_left.checked_sub(new.len())?;
        let end = change.start + old.len();
        // Track the untouched edges across edits in different coordinates.
        self.prefix = self.prefix.min(change.start);
        self.suffix = self.suffix.min(self.text.byte_len() - end);
        self.text.replace(change.start..end, new);
        Some(())
    }

    fn changed_text<'a>(&self, text: &'a Rope) -> crop::RopeSlice<'a> {
        let end = text.byte_len() - self.suffix;
        text.byte_slice(self.prefix.min(end)..end)
    }
}
