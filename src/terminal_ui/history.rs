//! The revision list and a bounded preview share the focused pane.
use super::{Document, Frame, Modifier, Rect, Style, Theme, safe_text};

fn inline(text: &str) -> String {
    safe_text(&text.replace('\n', "↵").replace('\t', "→"))
}

pub(super) fn paint(
    frame: &mut Frame,
    area: Rect,
    document: &Document,
    selected: usize,
    theme: &Theme,
) {
    let preview_rows = match area.height {
        0..=2 => 0,
        3..=4 => 2,
        _ => 3,
    };
    let height = area.height - preview_rows;
    let top = selected.saturating_sub(usize::from(height.saturating_sub(1)));
    let buffer = frame.buffer_mut();
    let width = usize::from(area.width);
    for row in 0..height {
        let Some(entry) = document.history_entry(top + usize::from(row)) else {
            break;
        };
        let parent = entry
            .parent
            .map_or_else(|| "root".into(), |parent| format!("from {parent}"));
        let preferred = entry
            .preferred_child
            .map_or_else(String::new, |child| format!(" → {child}"));
        let marks = match (entry.current, entry.saved) {
            (true, true) => " current, saved",
            (true, false) => " current",
            (false, true) => " saved",
            _ => "",
        };
        let y = area.y + row;
        let mut style = Style::default();
        if entry.id == selected {
            style = style
                .bg(theme.picker_selection.into())
                .add_modifier(Modifier::BOLD);
            buffer.set_style(Rect::new(area.x, y, area.width, 1), style);
        }
        let excerpt = inline(&document.history_excerpt(entry.id));
        let row = format!(" {}  {parent}{preferred}{marks}  {excerpt}", entry.id);
        buffer.set_stringn(area.x, y, row, width, style);
    }
    if preview_rows == 0 {
        return;
    }
    let y = area.y + height;
    let muted = Style::default().fg(theme.overlay_muted.into());
    let Some(preview) = document.history_preview(selected) else {
        buffer.set_stringn(area.x, y, " Change too large to preview", width, muted);
        return;
    };
    if preview_rows == 3 {
        let title = format!(" {} → {selected} · Enter visit · Esc cancel", preview.from);
        buffer.set_stringn(area.x, y, title, width, muted);
    }
    if preview.removed == preview.added {
        buffer.set_stringn(
            area.x,
            area.bottom() - 2,
            " No change in excerpt",
            width,
            muted,
        );
        return;
    }
    for (row, sign, text, color) in [
        (area.bottom() - 2, '-', preview.removed, theme.git.deleted),
        (area.bottom() - 1, '+', preview.added, theme.git.added),
    ] {
        if !text.is_empty() {
            let line = format!(" {sign} {}", inline(&text));
            buffer.set_stringn(area.x, row, line, width, Style::default().fg(color.into()));
        }
    }
}
