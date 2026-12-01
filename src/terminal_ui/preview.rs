use super::{
    Frame, Line, Position, Rect, Span, Style, Theme, clear_overlay, display_width, safe_text,
};
use crate::workspace::{BlameTable, DiffHunk, GitPreviewLine, PreviewCursor};
use ratatui::{style::Modifier, widgets::Paragraph};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn place_cursor(
    frame: &mut Frame,
    inner: Rect,
    row: usize,
    column: usize,
    text: &str,
    state: &mut PreviewCursor,
) {
    let mut cell = 0;
    let mut grapheme = 0;
    for next in text.graphemes(true) {
        let end = cell + display_width(next, cell);
        if grapheme == column || end >= usize::from(inner.width) {
            break;
        }
        cell = end;
        grapheme += 1;
    }
    // Normal-style caret stays on the last glyph, not the blank after it.
    if let Some(last) = text.graphemes(true).next_back()
        && grapheme == text.graphemes(true).count()
    {
        grapheme -= 1;
        cell = cell.saturating_sub(display_width(last, 0));
    }
    state.clamp_column(grapheme);
    frame.set_cursor_position(Position::new(inner.x + cell as u16, inner.y + row as u16));
}

pub(super) fn paint_git(
    frame: &mut Frame,
    pane: Rect,
    caret: Position,
    title: &str,
    diff: &[GitPreviewLine],
    state: &mut PreviewCursor,
    theme: &Theme,
) -> Option<Rect> {
    if pane.width == 0 || pane.height == 0 {
        return None;
    }
    let title = safe_text(title);
    let width = diff
        .iter()
        .map(|line| display_width(&line.text, 0))
        .chain([display_width(&title, 0)])
        .max()
        .unwrap_or(1)
        .saturating_add(1)
        .min(usize::from(pane.width)) as u16;
    let x = (caret.x + 1).min(pane.right() - width);
    let same_row = x > caret.x;
    let start = (caret.y + u16::from(!same_row)).max(pane.y);
    let height = (diff.len() + 1).min(16) as u16;
    let below = pane.bottom().saturating_sub(start);
    let above = caret.y.saturating_sub(pane.y);
    let rect = if below >= height || below >= above {
        Rect::new(x, start, width, height.min(below))
    } else {
        let height = height.min(above);
        Rect::new(x, caret.y - height, width, height)
    };
    if rect.height == 0 {
        return None;
    }
    clear_overlay(frame, rect, theme);
    let (offset, cursor) = state.layout(diff.len() + 1, usize::from(rect.height));
    for (row, index) in (offset..diff.len() + 1)
        .take(usize::from(rect.height))
        .enumerate()
    {
        let area = Rect::new(rect.x, rect.y + row as u16, rect.width, 1);
        let (line, text) = if index == 0 {
            (
                Line::styled(
                    title.as_str(),
                    Style::default()
                        .fg(theme.overlay_border.into())
                        .add_modifier(Modifier::BOLD),
                ),
                title.to_owned(),
            )
        } else {
            let line = &diff[index - 1];
            let normal = match line.text.as_bytes().first() {
                Some(b'+') => theme.git.added_background,
                Some(b'-') => theme.git.deleted_background,
                _ => theme.overlay_background,
            };
            let base = Style::default()
                .fg(theme.overlay_foreground.into())
                .bg(normal.into());
            frame.buffer_mut().set_style(area, base);
            let clean = |s: &str| safe_text(&s.replace('\t', "  "));
            let spans = if let Some(range) = &line.inline {
                let accent = match line.text.as_bytes().first() {
                    Some(b'-') => theme.git.deleted_inline,
                    _ if line.inserted => theme.git.added_inline,
                    _ => theme.git.changed_inline,
                };
                vec![
                    Span::styled(clean(&line.text[..range.start]), base),
                    Span::styled(clean(&line.text[range.clone()]), base.bg(accent.into())),
                    Span::styled(clean(&line.text[range.end..]), base),
                ]
            } else {
                vec![Span::styled(clean(&line.text), base)]
            };
            (Line::from(spans), clean(&line.text))
        };
        frame.render_widget(Paragraph::new(line), area);
        if let Some((cursor_row, column)) = cursor
            && cursor_row == row
        {
            place_cursor(frame, rect, row, column, &text, state);
        }
    }
    Some(rect)
}

/// The hunk is the same immutable data as the comparison. Look up only the
/// visible rows so a deletion does not require building another full patch.
pub(super) fn paint_comparison_hunk(
    frame: &mut Frame,
    pane: Rect,
    caret: Option<Position>,
    (index, total, hunk): (usize, usize, &DiffHunk),
    stale: bool,
    state: &mut PreviewCursor,
    theme: &Theme,
) -> Option<Rect> {
    let rows = hunk.before.len() + hunk.old.len() + hunk.new.len() + hunk.after.len();
    let rect = if state.focused {
        pane
    } else {
        let width = pane.width.min(80);
        let height = (rows + 1).min(9) as u16;
        if let Some(caret) = caret {
            let below_start = caret.y.saturating_add(1).max(pane.y).min(pane.bottom());
            let below = pane.bottom() - below_start;
            let above = caret.y.min(pane.bottom()).saturating_sub(pane.y);
            if below >= height || below >= above {
                Rect::new(pane.x, below_start, width, below.min(height))
            } else {
                let height = above.min(height);
                Rect::new(pane.x, pane.y + above - height, width, height)
            }
        } else {
            Rect::new(pane.x, pane.y, width, height.min(pane.height))
        }
    };
    if rect.is_empty() {
        return None;
    }
    clear_overlay(frame, rect, theme);
    let header = rect.height > 1 || !state.focused;
    let height = usize::from(rect.height) - usize::from(header);
    let (top, cursor) = state.layout(rows, height);
    if header {
        let current = cursor.map_or(top, |(row, _)| top + row) + 1;
        let snapshot = if stale { " snapshot" } else { "" };
        let title = format!("Hunk {index}/{total} · read-only{snapshot} · row {current}/{rows}");
        frame.buffer_mut().set_stringn(
            rect.x,
            rect.y,
            title,
            usize::from(rect.width),
            Style::default()
                .fg(theme.overlay_border.into())
                .add_modifier(Modifier::BOLD),
        );
    }
    for (row, index) in (top..rows).take(height).enumerate() {
        let Some(line) = patch_row(hunk, index) else {
            break;
        };
        let y = rect.y + u16::from(header) + row as u16;
        let bg = match line.sign {
            '-' => theme.git.deleted_background,
            '+' => theme.git.added_background,
            _ => theme.overlay_background,
        };
        let style = Style::default()
            .fg(theme.overlay_foreground.into())
            .bg(bg.into());
        let buffer = frame.buffer_mut();
        buffer.set_style(Rect::new(rect.x, y, rect.width, 1), style);
        let show_prefix = rect.width >= 10;
        let (x, _) = if show_prefix {
            buffer.set_stringn(
                rect.x,
                y,
                format!("{:>4} {} ", line.number, line.sign),
                usize::from(rect.width.saturating_sub(2)),
                style,
            )
        } else {
            (rect.x, y)
        };
        let width = usize::from(rect.right().saturating_sub(x));
        let mut text = safe_text(&line.text.replace('\t', "    ").replace('\r', "␍"));
        if line.no_newline {
            text.push_str(" [no newline]");
        }
        if let Some((cursor_row, column)) = cursor
            && cursor_row == row
        {
            let (visible, actual, cell) = reveal_column(&text, column, width, &mut state.left);
            buffer.set_stringn(x, y, visible, width, style);
            state.clamp_column(actual);
            frame.set_cursor_position(Position::new(x + cell as u16, y));
        } else {
            buffer.set_stringn(x, y, text, width, style);
        }
    }
    Some(rect)
}

pub(super) fn paint_file_blame(
    frame: &mut Frame,
    pane: Rect,
    table: &BlameTable,
    state: &mut PreviewCursor,
    theme: &Theme,
) -> Option<Rect> {
    if pane.is_empty() {
        return None;
    }
    clear_overlay(frame, pane, theme);
    let header = u16::from(pane.height > 1);
    let height = usize::from(pane.height - header);
    let (top, cursor) = state.layout(table.rows.len(), height);
    if header != 0 {
        frame.buffer_mut().set_stringn(
            pane.x,
            pane.y,
            "Git blame · read-only · ~ first parent · q close",
            usize::from(pane.width),
            Style::default()
                .fg(theme.overlay_border.into())
                .add_modifier(Modifier::BOLD),
        );
    }
    let prefix = if pane.width >= 42 {
        26
    } else if pane.width >= 20 {
        14
    } else {
        0
    };
    let source_width = usize::from(pane.width - prefix);
    for (screen, row) in table.rows.iter().skip(top).take(height).enumerate() {
        let y = pane.y + header + screen as u16;
        let selected = cursor.filter(|(row, _)| *row == screen);
        let bg = if selected.is_some() {
            theme.picker_selection
        } else {
            theme.overlay_background
        };
        let base = Style::default()
            .fg(theme.overlay_foreground.into())
            .bg(bg.into());
        let buffer = frame.buffer_mut();
        buffer.set_style(Rect::new(pane.x, y, pane.width, 1), base);
        if prefix != 0 {
            buffer.set_stringn(
                pane.x,
                y,
                format!("{:>4} {:<8}", top + screen + 1, row.commit),
                13,
                base.fg(theme.overlay_muted.into()),
            );
            if prefix > 14 {
                buffer.set_stringn(
                    pane.x + 14,
                    y,
                    safe_text(&row.author),
                    usize::from(prefix - 15),
                    base.fg(theme.overlay_muted.into()),
                );
            }
        }
        let x = pane.x + prefix;
        let text = safe_text(&row.text.replace('\t', "    ").replace('\r', "␍"));
        if let Some((_, column)) = selected {
            let (visible, actual, cell) =
                reveal_column(&text, column, source_width, &mut state.left);
            buffer.set_stringn(x, y, visible, source_width, base);
            state.clamp_column(actual);
            frame.set_cursor_position(Position::new(x + cell as u16, y));
        } else {
            buffer.set_stringn(x, y, text, source_width, base);
        }
    }
    Some(pane)
}

struct PatchRow<'a> {
    number: usize,
    text: &'a str,
    sign: char,
    no_newline: bool,
}

impl<'a> PatchRow<'a> {
    fn context(line: &'a crate::workspace::DiffContextLine) -> Self {
        Self {
            number: line.new_number,
            text: &line.text,
            sign: ' ',
            no_newline: false,
        }
    }
}

fn patch_row(hunk: &DiffHunk, mut index: usize) -> Option<PatchRow<'_>> {
    if let Some(line) = hunk.before.get(index) {
        return Some(PatchRow::context(line));
    }
    index -= hunk.before.len();
    for (lines, sign) in [(&hunk.old, '-'), (&hunk.new, '+')] {
        if let Some(line) = lines.get(index) {
            return Some(PatchRow {
                number: line.number,
                text: &line.text,
                sign,
                no_newline: line.no_newline,
            });
        }
        index -= lines.len();
    }
    hunk.after.get(index).map(PatchRow::context)
}

fn reveal_column<'a>(
    text: &'a str,
    requested: usize,
    width: usize,
    left: &mut usize,
) -> (&'a str, usize, usize) {
    let mut start = 0;
    let mut caret = None;
    for (column, (byte, glyph)) in text.grapheme_indices(true).enumerate() {
        if column == *left {
            start = byte;
        }
        caret = Some((column, byte, glyph));
        if column == requested {
            break;
        }
    }
    let Some((column, at, glyph)) = caret else {
        *left = 0;
        return (text, 0, 0);
    };
    if column < *left {
        if column < requested {
            // A shorter row cannot preserve the previous horizontal anchor.
            *left = 0;
        } else {
            *left = column;
            start = at;
        }
    }
    let fit = width.saturating_sub(display_width(glyph, 0).max(1));
    let cells = display_width(&text[start..at], 0);
    if cells <= fit {
        return (&text[start..], column, cells);
    }
    // Move the left edge only when the target would leave the viewport.
    start = at;
    let mut cells = 0;
    *left = column;
    for (byte, preceding) in text[..at].grapheme_indices(true).rev() {
        let next = cells + display_width(preceding, 0);
        if next > fit {
            break;
        }
        start = byte;
        cells = next;
        *left -= 1;
    }
    (&text[start..], column, cells)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn a_wide_hunk_stays_inside_a_narrow_pane_and_off_the_source_caret() {
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        let mut state = PreviewCursor::default();
        state.focused = true;
        let source = Position::new(18, 4);
        let pane = Rect::new(0, 0, 20, 5);
        terminal
            .draw(|frame| {
                let rect = paint_git(
                    frame,
                    pane,
                    source,
                    "Hunk 2 of 3",
                    &[GitPreviewLine {
                        text: "+A replacement line that is wider than the pane 界".into(),
                        inline: None,
                        inserted: false,
                    }],
                    &mut state,
                    &Theme::MACCHIATO,
                )
                .unwrap();
                assert_eq!(rect, Rect::new(0, 2, 20, 2));
                assert!(!rect.contains(source));
            })
            .unwrap();
        assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(0, 2));
    }
}
