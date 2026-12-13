//! Bounded display of the unfinished Normal/Visual key sequence.
use super::{Input, columns::cell_width};
use unicode_segmentation::UnicodeSegmentation;

pub(super) const SHOWCMD_COLUMNS: usize = 10;

/// Keep the newest whole graphemes when the key sequence exceeds its budget.
pub(crate) fn suffix(text: &str, width: usize) -> &str {
    let mut remaining = width;
    for (offset, grapheme) in text.grapheme_indices(true).rev() {
        let Some(next) = remaining.checked_sub(cell_width(grapheme, 0)) else {
            return &text[offset + grapheme.len()..];
        };
        remaining = next;
    }
    text
}

pub(super) fn label<'a>(input: &Input, bytes: &'a mut [u8; 4]) -> &'a str {
    match *input {
        Input::Char(' ') => "<20>",
        Input::Control(' ') => "^@",
        Input::Control(ch) if ch.is_ascii_graphic() => {
            bytes[0] = b'^';
            bytes[1] = ch.to_ascii_uppercase() as u8;
            std::str::from_utf8(&bytes[..2]).expect("ASCII key notation")
        }
        Input::Char(ch) if !ch.is_control() => ch.encode_utf8(bytes),
        Input::Escape => "^[",
        Input::Enter => "^M",
        Input::Tab => "^I",
        Input::Backspace => "<BS>",
        Input::Delete => "<Del>",
        Input::Left => "<Left>",
        Input::Right => "<Right>",
        Input::Up => "<Up>",
        Input::Down => "<Down>",
        Input::Home => "<Home>",
        Input::End => "<End>",
        Input::Char(_) | Input::Control(_) | Input::Paste(_) => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::Modal;

    #[test]
    fn unfinished_sequences_echo_the_keys_rather_than_the_parser_state() {
        let cases: &[(&str, &[&str])] = &[
            ("2d3iw", &["2", "2d", "2d3", "2d3i", ""]),
            ("d2fx", &["d", "d2", "d2f", ""]),
            ("\"adiw", &["\"", "\"a", "\"ad", "\"adi", ""]),
            ("[d", &["[", ""]),
            ("gg", &["g", ""]),
            ("zx", &["z", ""]),
            ("ra", &["r", ""]),
            ("@a", &["@", ""]),
            ("qa", &["q", ""]),
            ("3\u{17}2s", &["3", "3^W", "3^W2", ""]),
            ("gD", &["g", ""]),
            ("  p", &["<20>", "<20><20>", ""]),
            ("Sp", &["S", ""]),
            ("ysiw)", &["y", "ys", "ysi", "ysiw", ""]),
            ("cs])", &["c", "cs", "cs]", ""]),
            ("cs界", &["c", "cs", ""]),
            ("v2l", &["", "2", ""]),
            ("0", &[""]),
        ];
        for (sequence, expected) in cases {
            let mut modal = Modal::default();
            assert_eq!(sequence.chars().count(), expected.len());
            for (key, &prefix) in sequence.chars().zip(*expected) {
                let input = match key {
                    '\u{17}' => Input::Control('w'),
                    ch => Input::Char(ch),
                };
                modal.handle(input);
                assert_eq!(modal.pending_keys(), prefix, "{sequence:?} at {key:?}");
            }
        }
    }

    #[test]
    fn long_counts_keep_only_the_rightmost_keys_and_clear_at_the_boundary() {
        let mut modal = Modal::default();
        for ch in "10000000000023".chars() {
            modal.handle(Input::Char(ch));
        }
        assert_eq!(modal.pending_keys(), "0000000023");
        modal.handle(Input::Char('j'));
        assert_eq!(modal.pending_keys(), "");
        modal.handle(Input::Char('d'));
        modal.handle(Input::Escape);
        assert_eq!(modal.pending_keys(), "");
        assert_eq!(suffix("cs界", 3), "s界");
        assert_eq!(suffix("cs界", 1), "");
    }
}
