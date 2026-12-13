//! Paint the queue in its reserved transcript rows, independently of the draft.
use super::{DocumentStyle, Frame, Position, Rect, Style, Theme, Workspace, paint_pane, syntax};
use crate::workspace::{PiQueueKind, PiQueuePanel, PiQueueRowLabel};

pub(super) fn paint(
    frame: &mut Frame,
    area: Rect,
    workspace: &Workspace,
    theme: &Theme,
) -> Option<Position> {
    let panel = workspace.pi_queue_panel()?;
    let focused = workspace.pi_queue_focused();
    let total = workspace.pi_queue_count();
    let background = Style::default()
        .bg(theme.overlay_background.into())
        .fg(theme.overlay_foreground.into());
    frame.buffer_mut().set_style(area, background);
    paint_header(frame, area, panel, focused, total, theme);
    if area.height == 1 {
        return None;
    }

    let badge = Workspace::pi_queue_badge_width(area.width);
    let body = Rect::new(
        area.x + badge,
        area.y + 1,
        area.width - badge,
        area.height - 1,
    );
    let buffer = &panel.buffer;
    let viewport = buffer.view.viewport()?;
    for (row, line) in (buffer.view.top_line..buffer.document.line_count())
        .take(usize::from(body.height))
        .enumerate()
    {
        let y = body.y + row as u16;
        if focused && panel.selected_row() == Some(line) {
            frame.buffer_mut().set_style(
                Rect::new(area.x, y, area.width, 1),
                Style::default().bg(theme.picker_preview_line.into()),
            );
        }
        if let Some(label) = panel.row_label(line) {
            paint_badge(frame, area.x, y, badge, label, theme);
        }
    }
    paint_pane(
        frame,
        body,
        &buffer.document,
        &buffer.view,
        viewport,
        None,
        DocumentStyle {
            theme,
            highlights: syntax::Layers::default(),
            focused,
            explorer: None,
            guide: None,
            bracket_mode: None,
            git: None,
            coverage: None,
            spelling: &[],
            occurrences: &[],
            argument: None,
            yank: buffer.yank_shape().filter(|_| focused),
            surround: None,
            substitution: None,
        },
    )
}

fn paint_header(
    frame: &mut Frame,
    area: Rect,
    panel: &PiQueuePanel,
    focused: bool,
    total: usize,
    theme: &Theme,
) {
    let title = if area.width >= 9 {
        format!("Queue {total}")
    } else {
        format!("Q{total}")
    };
    let title_style = Style::default()
        .fg(if focused {
            theme.picker_accent
        } else {
            theme.overlay_border
        }
        .into())
        .bold();
    let (x, _) =
        frame
            .buffer_mut()
            .set_stringn(area.x, area.y, title, usize::from(area.width), title_style);
    let hint = if area.height == 1 && focused {
        " · Resize · Esc draft".to_owned()
    } else if focused {
        match panel.selected_origin() {
            Some(origin) => format!(" · {} · From {origin} · Esc draft", panel.action_hint()),
            None => format!(" · {} · Esc draft", panel.action_hint()),
        }
    } else {
        " · Space Space u".to_owned()
    };
    if x < area.right() {
        frame.buffer_mut().set_stringn(
            x,
            area.y,
            hint,
            usize::from(area.right() - x),
            Style::default().fg(theme.overlay_muted.into()),
        );
    }
}

fn paint_badge(
    frame: &mut Frame,
    x: u16,
    y: u16,
    width: u16,
    label: PiQueueRowLabel,
    theme: &Theme,
) {
    let text = match width {
        22 => label.text,
        10 => label.compact,
        _ => label.short,
    };
    let color = match label.kind {
        PiQueueKind::Steer => theme.picker_accent,
        PiQueueKind::RemoteFollowUp => theme.overlay_border,
        PiQueueKind::FollowUp => theme.git.added,
        PiQueueKind::Recovery | PiQueueKind::UnsentDraft => theme.virtual_text.warn_foreground,
        PiQueueKind::Compact => theme.syntax.keyword,
    };
    frame.buffer_mut().set_stringn(
        x,
        y,
        text,
        usize::from(width),
        Style::default().fg(color.into()).bold(),
    );
}
