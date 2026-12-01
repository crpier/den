//! The explicit, cursor-anchored diagnostic detail popup.
use super::{
    Frame, Line, Position, Rect, Style, Theme, clear_overlay, display_width, preview::place_cursor,
    safe_text, virtual_text,
};
use crate::workspace::Workspace;
use ratatui::widgets::{Block, Padding, Paragraph};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn paint(
    frame: &mut Frame,
    body: Rect,
    caret: Position,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Rect> {
    let mut issues: Vec<_> = workspace.diagnostics_on_cursor_line().collect();
    if issues.is_empty() || body.width < 12 {
        return None;
    }
    issues.sort_by_key(|issue| issue.severity);
    let mut lines = Vec::new();
    for (index, issue) in issues.into_iter().enumerate() {
        let style = virtual_text::chunk_style(issue.severity.style(), theme);
        let style = style
            .fg
            .map_or(Style::default(), |color| Style::default().fg(color));
        let prefix = issue.source.as_ref().map_or_else(
            || issue.severity.label().to_owned(),
            |source| format!("{} · {}", issue.severity.label(), safe_text(source)),
        );
        let message = issue.message.replace("\r\n", "\n");
        for (n, line) in message.split('\n').enumerate() {
            let line = safe_text(&line.replace('\t', "  "));
            lines.push((
                if n == 0 {
                    format!("{}. {prefix}: {line}", index + 1)
                } else {
                    format!("   {line}")
                },
                style,
            ));
        }
    }
    let longest = lines
        .iter()
        .map(|(line, _)| display_width(line, 0))
        .max()
        .unwrap_or(0);
    let width = (longest + 4).clamp(18, 68).min(usize::from(body.width)) as u16;
    let inner_width = usize::from(width - 4);
    let mut rows = Vec::new();
    for (line, style) in lines {
        let mut start = 0;
        let mut cells = 0;
        for (at, grapheme) in line.grapheme_indices(true) {
            let advance = display_width(grapheme, cells);
            if cells + advance > inner_width {
                rows.push(Line::styled(line[start..at].to_owned(), style));
                start = at;
                cells = 0;
            }
            cells += advance;
        }
        rows.push(Line::styled(line[start..].to_owned(), style));
    }
    let below = body.bottom().saturating_sub(caret.y + 1);
    let above = caret.y.saturating_sub(body.y);
    let needed = rows.len().saturating_add(2).min(12) as u16;
    let below_preferred = below >= needed || below >= above;
    let height = needed.min(if below_preferred { below } else { above });
    if height < 3 {
        return None;
    }
    let visible = usize::from(height - 2);
    let state = &mut workspace.preview.as_mut()?.cursor;
    let (offset, cursor) = state.layout(rows.len(), visible);
    let rect = Rect::new(
        caret.x.min(body.right() - width),
        if below_preferred {
            caret.y + 1
        } else {
            caret.y - height
        },
        width,
        height,
    );
    clear_overlay(frame, rect, theme);
    let border = Block::bordered()
        .title(" Diagnostics ")
        .padding(Padding::horizontal(1))
        .border_style(Style::default().fg(theme.overlay_border.into()));
    if let Some((row, column)) = cursor {
        let text = rows[offset + row]
            .spans
            .first()
            .map_or("", |span| span.content.as_ref());
        place_cursor(
            frame,
            Rect::new(rect.x + 2, rect.y + 1, width - 4, height - 2),
            row,
            column,
            text,
            state,
        );
    }
    frame.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(offset)
                .take(visible)
                .collect::<Vec<_>>(),
        )
        .block(border),
        rect,
    );
    Some(rect)
}
