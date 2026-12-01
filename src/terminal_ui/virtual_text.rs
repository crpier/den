//! Neovim-style `eol` virtual text: paint cells without moving document positions.
use super::{Buffer, Modifier, Rect, Style, Theme, display_width};
use crate::document::{VirtualTextChunk, VirtualTextStyle};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn paint<'a>(
    buffer: &mut Buffer,
    text_row: Rect,
    eol: usize,
    left: usize,
    chunks: impl Iterator<Item = &'a VirtualTextChunk>,
    theme: &Theme,
) {
    // Neovim reserves the EOL cell itself (including on an empty line).
    // If EOL has scrolled away to the left, reserve the first visible text cell instead.
    let mut col = eol.saturating_sub(left).saturating_add(1);
    let width = usize::from(text_row.width);
    for chunk in chunks {
        let style = chunk_style(chunk.style, theme);
        for grapheme in chunk.text.graphemes(true) {
            if col >= width {
                return;
            }
            let x = text_row.x + col as u16;
            let remaining = width - col;
            let cells = if grapheme == "\t" {
                let cells = display_width(grapheme, col).min(remaining);
                buffer.set_stringn(x, text_row.y, " ".repeat(cells), cells, style);
                cells
            } else if grapheme.chars().any(char::is_control) {
                let printable: String = if grapheme.is_ascii() {
                    grapheme
                        .bytes()
                        .flat_map(|byte| ['^', char::from(byte ^ 0x40)])
                        .collect()
                } else {
                    grapheme.chars().flat_map(char::escape_default).collect()
                };
                let cells = printable.len().min(remaining);
                buffer.set_stringn(x, text_row.y, printable, cells, style);
                cells
            } else {
                let cells = display_width(grapheme, col);
                if cells > remaining {
                    // Match Neovim's styled blank when a wide glyph cannot fit whole.
                    buffer.set_stringn(x, text_row.y, " ".repeat(remaining), remaining, style);
                    return;
                }
                buffer.set_stringn(x, text_row.y, grapheme, cells, style);
                if cells > 1 {
                    buffer.set_style(Rect::new(x, text_row.y, cells as u16, 1), style);
                }
                cells
            };
            col += cells;
        }
    }
}

pub(super) fn chunk_style(style: VirtualTextStyle, theme: &Theme) -> Style {
    let colors = &theme.virtual_text;
    let (fg, bg) = match style {
        VirtualTextStyle::Plain => return Style::default(),
        VirtualTextStyle::Error => (colors.error_foreground, colors.error_background),
        VirtualTextStyle::Warn => (colors.warn_foreground, colors.warn_background),
        VirtualTextStyle::Info => (colors.info_foreground, colors.info_background),
        VirtualTextStyle::Hint => (colors.hint_foreground, colors.hint_background),
    };
    Style::default()
        .fg(fg.into())
        .bg(bg.into())
        .add_modifier(Modifier::ITALIC)
}
