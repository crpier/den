//! Literal text with semantic accents for a read-only generated buffer.
use std::ops::Range;

use super::rendered_markdown::PiTone;

#[derive(Default)]
pub(crate) struct GeneratedText {
    pub(super) text: String,
    pub(super) tones: Vec<(Range<usize>, PiTone)>,
}

impl GeneratedText {
    pub(crate) fn push(&mut self, text: &str, tone: PiTone) {
        let start = self.text.len();
        self.text.push_str(text);
        if tone != PiTone::Plain && !text.is_empty() {
            self.tones.push((start..self.text.len(), tone));
        }
    }

    pub(crate) fn line(&mut self, text: &str, tone: PiTone) {
        self.push(text, tone);
        self.text.push('\n');
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct GeneratedStyle {
    pub(super) label: &'static str,
    pub(super) tones: Vec<(Range<usize>, PiTone)>,
}
