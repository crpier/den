//! Native-looking Pi dialogs rendered with Den's existing input and buffer painters.
use super::{
    DocumentStyle, Frame, Line, Modifier, Paragraph, Position, Rect, Span, Style, Theme, Workspace,
    clear_overlay, command_prompt_area, display_width, history_label, paint_command_prompt,
    paint_input, paint_pane, safe_text, search_prompt_area, syntax,
};
use crate::workspace::{PaneArea, PiNoticeLevel, PiQuestionView};
use ratatui::{buffer::Buffer, widgets::Block};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(test)]
mod annotation_peek_tests;
#[cfg(test)]
mod progress_tests;
#[cfg(test)]
mod tests;

pub(super) fn status_details(
    workspace: &Workspace,
    width: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut budget = width;
    let mut details = Vec::new();
    for (level, entry) in workspace.pi_status_entries() {
        if budget < 5 {
            break;
        }
        let entry = safe_text(entry);
        let cells = display_width(&entry, 0);
        if cells == 0 || (cells + 3 > budget && !details.is_empty()) {
            continue;
        }
        let color = match level {
            PiNoticeLevel::Info => theme.overlay_border,
            PiNoticeLevel::Warning => theme.virtual_text.warn_foreground,
            PiNoticeLevel::Error => theme.virtual_text.error_foreground,
        };
        details.push(Span::raw(" · "));
        details.push(Span::styled(
            history_label(&entry, budget - 3),
            Style::default().fg(color.into()),
        ));
        budget = budget.saturating_sub(cells + 3);
    }
    details
}

pub(super) fn paint_question(
    frame: &mut Frame,
    area: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> (Option<Rect>, Option<Position>) {
    if area.is_empty() {
        return (None, None);
    }
    let Some(question) = workspace.pi_question_view() else {
        return (None, None);
    };
    match question {
        PiQuestionView::Confirm {
            title,
            message,
            first_row,
        } => {
            let width = area.width.min(60);
            let bordered = width >= 18 && area.height >= 5;
            let border = usize::from(bordered) * 2;
            let text_width = usize::from(width) - border;
            let title = safe_text(title);
            let message = safe_text(message);
            let rows = wrapped_rows(&title, text_width)
                .into_iter()
                .map(|row| Line::styled(row, Style::default().add_modifier(Modifier::BOLD)))
                .chain(
                    wrapped_rows(&message, text_width)
                        .into_iter()
                        .map(Line::from),
                )
                .collect::<Vec<_>>();
            let height = area.height.min((rows.len() + 1 + border) as u16);
            let (rect, body) = panel(
                frame,
                area,
                width,
                height,
                bordered,
                "Pi confirmation",
                theme,
            );
            let text_height = body.height.saturating_sub(1);
            let last_start = rows.len().saturating_sub(usize::from(text_height));
            let start = first_row.min(last_start);
            let question_rows = rows
                .into_iter()
                .skip(start)
                .take(usize::from(text_height))
                .collect::<Vec<_>>();
            let body_width = usize::from(body.width);
            let actions = if last_start == 0 {
                ["y Yes · n No · Esc Cancel", "y / n · Esc", "y/n Esc"]
            } else {
                [
                    "y Yes · n No · Esc Cancel · j/k Scroll",
                    "y/n Esc · ↑↓",
                    "y/n Esc",
                ]
            };
            let actions = actions
                .into_iter()
                .find(|label| display_width(label, 0) <= body_width)
                .filter(|_| {
                    question_rows
                        .iter()
                        .any(|row| (1..=body_width).contains(&row.width()))
                });
            let decision = workspace.confirmation();
            let warming_up = workspace.confirmation_warming_up();
            let help = match (actions, warming_up) {
                (Some(actions), false) => actions,
                (Some(_), true) if body_width >= 10 => "Esc Cancel",
                (None, _) if body_width >= 12 => "Resize · Esc",
                _ => "Esc",
            };
            frame.render_widget(
                Paragraph::new(question_rows),
                Rect {
                    height: text_height,
                    ..body
                },
            );
            footer(
                frame,
                Rect::new(body.x, body.y + text_height, body.width, 1),
                help,
                theme,
            );
            workspace.layout_pi_confirmation(last_start);
            workspace
                .report_confirmation_drawn(decision.filter(|_| actions.is_some() && !warming_up));
            (Some(rect), None)
        }
        PiQuestionView::Input {
            title,
            placeholder,
            prompt,
            message,
        } => {
            let width = area.width.min(62);
            let bordered = width >= 16 && area.height >= 4;
            let title = format!("Pi · {}", safe_text(title));
            let (rect, body) = panel(
                frame,
                area,
                width,
                4.min(area.height),
                bordered,
                &title,
                theme,
            );
            let line = Rect::new(body.x, body.y, body.width, 1);
            if prompt.text.is_empty() && !placeholder.is_empty() && body.width > 2 {
                frame.buffer_mut().set_stringn(
                    body.x + 2,
                    body.y,
                    safe_text(placeholder),
                    usize::from(body.width - 2),
                    Style::default().fg(theme.overlay_muted.into()),
                );
            }
            let caret = paint_input(frame.buffer_mut(), line, prompt, theme);
            frame.set_cursor_position(caret);
            if body.height > 1 {
                let hint = if !message.is_empty() {
                    safe_text(message)
                } else if body.width >= 26 {
                    "Enter Reply · Ctrl-c Cancel".into()
                } else {
                    "Enter · Ctrl-c".into()
                };
                footer(
                    frame,
                    Rect::new(body.x, body.y + 1, body.width, 1),
                    &hint,
                    theme,
                );
            }
            (Some(rect), Some(caret))
        }
        PiQuestionView::Editor { title } => {
            let title = format!("Pi · {}", safe_text(title));
            paint_editor(frame, area, workspace, &title, theme)
        }
    }
}

fn wrapped_rows(mut text: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    text = text.trim();
    while !text.is_empty() {
        let (mut cells, mut end, mut space) = (0, 0, None);
        for (at, grapheme) in text.grapheme_indices(true) {
            let advance = display_width(grapheme, cells);
            if cells != 0 && cells + advance > width {
                break;
            }
            cells += advance;
            end = at + grapheme.len();
            if grapheme.trim().is_empty() {
                space = Some(at);
            }
        }
        if end < text.len() {
            end = space.filter(|&space| space > 0).unwrap_or(end);
        }
        rows.push(&text[..end]);
        text = text[end..].trim_start();
    }
    rows
}

fn panel(
    frame: &mut Frame,
    area: Rect,
    width: u16,
    height: u16,
    bordered: bool,
    title: &str,
    theme: &Theme,
) -> (Rect, Rect) {
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 4,
        width,
        height,
    );
    clear_overlay(frame, rect, theme);
    if bordered {
        let title = history_label(title, usize::from(width.saturating_sub(4)));
        let block = Block::bordered()
            .border_style(Style::default().fg(theme.overlay_border.into()))
            .title(Line::styled(
                format!(" {title} "),
                Style::default().fg(theme.picker_accent.into()).bold(),
            ));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        (rect, inner)
    } else {
        (rect, rect)
    }
}

fn footer(frame: &mut Frame, rect: Rect, text: &str, theme: &Theme) {
    frame.render_widget(
        Paragraph::new(text).style(Style::default().fg(theme.overlay_border.into())),
        rect,
    );
}

fn paint_editor(
    frame: &mut Frame,
    area: Rect,
    workspace: &mut Workspace,
    title: &str,
    theme: &Theme,
) -> (Option<Rect>, Option<Position>) {
    let width = area.width.min(92);
    let height = area.height.min(20);
    let (rect, mut body) = panel(
        frame,
        area,
        width,
        height,
        width >= 12 && height >= 5,
        title,
        theme,
    );
    let help = body.height > 1;
    if help {
        body.height -= 1;
    }
    let Some(view) = workspace.prepare_pi_question_editor(PaneArea {
        x: body.x,
        y: body.y,
        width: body.width,
        height: body.height,
    }) else {
        return (Some(rect), None);
    };
    let editor = view.buffer;
    let cursor = paint_local_editor(frame, body, editor, theme);
    if help {
        let text = if !view.message.is_empty() {
            safe_text(view.message)
        } else if body.width >= 30 {
            "Ctrl-y Reply · Ctrl-c Cancel".into()
        } else {
            "Ctrl-y · Ctrl-c".into()
        };
        footer(
            frame,
            Rect::new(body.x, body.bottom(), body.width, 1),
            &text,
            theme,
        );
    }
    if let Some(prompt) = view.prompt {
        let local = command_prompt_area(body, 0);
        let badge = editor
            .search_mode_label()
            .map(|mode| ("Reply search", mode));
        paint_command_prompt(frame, local, prompt, badge, None, false, theme);
    } else if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
    (Some(rect), cursor)
}

pub(super) fn paint_annotation_row(
    buffer: &mut Buffer,
    area: Rect,
    label: &str,
    selected: bool,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let style = if selected {
        Style::default().bg(theme.selection.into()).bold()
    } else {
        Style::default()
    };
    let (x, y) = (area.x, area.y);
    buffer.set_stringn(
        x,
        y,
        "▸ ",
        usize::from(area.width),
        style.fg(theme.syntax.operator.into()).bold(),
    );
    if area.width > 2 {
        let width = usize::from(area.width - 2);
        let label = super::buffer_row::identity_suffix(&safe_text(label), width);
        buffer.set_stringn(
            x + 2,
            y,
            label,
            width,
            style.fg(theme.overlay_foreground.into()),
        );
    }
}

pub(super) fn paint_annotation(
    frame: &mut Frame,
    area: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> (Option<Rect>, Option<Position>) {
    if area.is_empty() {
        return (None, None);
    }
    let Some((label, editing, _)) = workspace.pi_annotation_overlay() else {
        return (None, None);
    };
    let title = format!(
        "{} · {}",
        if editing {
            "Edit quote"
        } else {
            "Source quote"
        },
        safe_text(label)
    );
    let width = area.width.min(92);
    let height = area.height.min(16);
    let (rect, mut body) = panel(
        frame,
        area,
        width,
        height,
        width >= 12 && height >= 5,
        &title,
        theme,
    );
    let help = body.height > 1;
    if help {
        body.height -= 1;
    }
    let Some(view) = workspace.prepare_pi_annotation(PaneArea {
        x: body.x,
        y: body.y,
        width: body.width,
        height: body.height,
    }) else {
        return (Some(rect), None);
    };
    let editor = view.buffer;
    let cursor = paint_local_editor(frame, body, editor, theme);
    if help {
        let feedback = editor
            .direct_search_feedback()
            .or_else(|| editor.search_prompt_feedback());
        let hint = if let Some(feedback) = feedback {
            safe_text(feedback)
        } else if !editing && editor.modal.rejecting_insert() && body.width < 25 {
            "Esc Resume".into()
        } else if !view.message.is_empty() {
            safe_text(view.message)
        } else if editing && body.width >= 39 {
            "Esc twice from Insert · Ctrl-c Discard".into()
        } else if editing {
            "Esc Return · Ctrl-c".into()
        } else if editor.document.is_empty() && body.width >= 32 {
            "Empty quote · K Edit · Esc Close".into()
        } else if body.width >= 40 {
            "j/k Move · / Search · K Edit · Esc Close".into()
        } else if body.width >= 18 {
            "K Edit · Esc Close".into()
        } else {
            "K · Esc".into()
        };
        footer(
            frame,
            Rect::new(body.x, body.bottom(), body.width, 1),
            &hint,
            theme,
        );
    }
    if let Some(prompt) = view.prompt {
        let hit = editor.view.search_preview_hit(editor.document.revision());
        let hit_row = cursor
            .filter(|_| hit.is_some())
            .map(|caret| Rect::new(body.x, caret.y, body.width, 1));
        let local = search_prompt_area(body, hit_row, 0);
        let badge = editor
            .search_mode_label()
            .map(|mode| ("Quote search", mode));
        paint_command_prompt(frame, local, prompt, badge, None, false, theme);
    } else if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
    (Some(rect), cursor)
}

fn paint_local_editor(
    frame: &mut Frame,
    body: Rect,
    editor: &crate::workspace::modal_target::ModalTarget,
    theme: &Theme,
) -> Option<Position> {
    paint_pane(
        frame,
        body,
        &editor.document,
        &editor.view,
        editor.view.viewport()?,
        None,
        DocumentStyle {
            theme,
            highlights: syntax::Layers::default(),
            focused: true,
            explorer: None,
            guide: None,
            bracket_mode: None,
            git: None,
            coverage: None,
            spelling: &[],
            occurrences: &[],
            argument: None,
            yank: editor.yank_shape(),
            surround: None,
            substitution: None,
        },
    )
}
