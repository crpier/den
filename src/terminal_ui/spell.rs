use super::{clear_overlay, safe_text};
use crate::{theme::Theme, workspace::SpellMenu};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    widgets::Block,
};
use unicode_width::UnicodeWidthStr;

pub(super) fn paint(
    frame: &mut Frame,
    area: Rect,
    caret: Position,
    menu: SpellMenu<'_>,
    theme: &Theme,
) -> Option<Rect> {
    let above = caret.y.saturating_sub(area.y);
    let below = area.bottom().saturating_sub(caret.y.saturating_add(1));
    let wanted = menu.choices.len() as u16 + 2;
    let place_below = below >= wanted || below >= above;
    let height = wanted.min(if place_below { below } else { above });
    let title = safe_text(&format!(" Spell: {} ", menu.word));
    let width = (menu.choices.iter().map(|s| s.width()).max().unwrap_or(0) + 4)
        .max(title.width() + 2)
        .clamp(25, 60)
        .min(usize::from(area.width)) as u16;
    if width < 5 || height < 3 {
        return None;
    }
    let rect = Rect::new(
        caret.x.max(area.x).min(area.right() - width),
        if place_below {
            caret.y + 1
        } else {
            caret.y - height
        },
        width,
        height,
    );
    clear_overlay(frame, rect, theme);
    let block = Block::bordered()
        .border_style(Style::default().fg(theme.overlay_border.into()))
        .title(title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let rows = usize::from(inner.height);
    let offset = menu.selected.saturating_add(1).saturating_sub(rows);
    for (i, choice) in menu.choices.iter().enumerate().skip(offset).take(rows) {
        let y = inner.y + (i - offset) as u16;
        let style =
            Style::default()
                .fg(theme.overlay_foreground.into())
                .bg(if i == menu.selected {
                    theme.picker_selection.into()
                } else {
                    theme.overlay_background.into()
                });
        let buffer = frame.buffer_mut();
        buffer.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        buffer.set_stringn(
            inner.x + 1,
            y,
            safe_text(choice),
            usize::from(inner.width - 1),
            style,
        );
    }
    Some(rect)
}
