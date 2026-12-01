//! Shared display geometry for the document view and block selections.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub const TAB_WIDTH: usize = 2;

pub fn cell_width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        TAB_WIDTH - column % TAB_WIDTH
    } else {
        UnicodeWidthStr::width(grapheme).max(1)
    }
}

pub(crate) fn printable_ascii(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| matches!(byte, b' '..=b'~'))
}

pub fn display_width(text: &str, start_column: usize) -> usize {
    if printable_ascii(text.as_bytes()) {
        return text.len();
    }
    text.graphemes(true).fold(start_column, |column, grapheme| {
        column + cell_width(grapheme, column)
    }) - start_column
}
