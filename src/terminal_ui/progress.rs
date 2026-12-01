//! A separate toast whose lifetime follows LSP work rather than command feedback.
use super::{Frame, Line, Modifier, Position, Rect, Span, Style, Theme, clear_overlay, safe_text};
use crate::lsp::Progress;
use ratatui::widgets::{Block, Padding, Paragraph};
use std::time::{Duration, Instant};

const LINGER: Duration = Duration::from_millis(1500);
const FINAL_LINGER: Duration = Duration::from_millis(750);

pub(super) fn deadline(progress: &Progress, now: Instant) -> Option<Instant> {
    progress
        .tasks()
        .iter()
        .filter_map(|task| task.completion_deadline(LINGER, FINAL_LINGER))
        .filter(|&deadline| deadline > now)
        .min()
}

pub(super) struct Toast {
    pub rect: Rect,
    rows: Vec<Line<'static>>,
}

impl Toast {
    pub(super) fn layout(
        progress: &Progress,
        now: Instant,
        body: Rect,
        caret: Option<Position>,
        protected: Option<Rect>,
        theme: &Theme,
    ) -> Option<Self> {
        let limit = usize::from(body.height.saturating_sub(3).min(body.height / 3).min(5));
        if body.width < 24 || limit == 0 {
            return None;
        }
        let mut tasks: Vec<_> = progress
            .tasks()
            .iter()
            .filter(|task| {
                task.completion_deadline(LINGER, FINAL_LINGER)
                    .is_none_or(|end| end > now)
            })
            .collect();
        if tasks.is_empty() {
            return None;
        }
        let mut overflow = 0;
        if tasks.len() > limit {
            // Prefer active tasks when compressed. Reserve a summary row when there is room.
            tasks.sort_by_key(|task| task.finished_at.is_some());
            let shown = if limit > 1 { limit - 1 } else { limit };
            overflow = tasks.len() - shown;
            tasks.truncate(shown);
        }
        let muted = Style::default().fg(theme.overlay_muted.into());
        let accent = Style::default().fg(theme.progress_task.into());
        let mut rows: Vec<_> = tasks
            .into_iter()
            .map(|task| {
                let marker = if task.finished_at.is_some() {
                    "✓"
                } else {
                    "•"
                };
                let percent = task
                    .percentage
                    .map_or_else(String::new, |n| format!("{n}% "));
                let mut row = vec![
                    Span::styled(format!("{marker} {percent}"), muted),
                    Span::styled(safe_text(&task.title), accent),
                ];
                if let Some(message) = task
                    .message
                    .as_deref()
                    .filter(|message| *message != task.title)
                {
                    row.push(Span::styled(format!(" · {}", safe_text(message)), muted));
                }
                Line::from(row)
            })
            .collect();
        if overflow > 0 && limit > 1 {
            rows.push(Line::styled(format!("+{overflow} more"), muted));
        }
        let width = (body.width - body.width / 3).clamp(18, 48);
        let rect = Rect::new(
            body.right() - width - 1,
            body.y + 1,
            width,
            rows.len() as u16 + 2,
        );
        if caret.is_some_and(|caret| rect.contains(caret))
            || protected.is_some_and(|overlay| rect.intersects(overlay))
        {
            return None;
        }
        Some(Self { rect, rows })
    }

    pub(super) fn paint(self, frame: &mut Frame, theme: &Theme) {
        clear_overlay(frame, self.rect, theme);
        frame.render_widget(
            Paragraph::new(self.rows).block(
                Block::bordered()
                    .title(Span::styled(
                        " rust-analyzer ",
                        Style::default()
                            .fg(theme.overlay_border.into())
                            .add_modifier(Modifier::BOLD),
                    ))
                    .padding(Padding::horizontal(1))
                    .border_style(Style::default().fg(theme.overlay_border.into())),
            ),
            self.rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finishing_last_task_shortens_the_toast_without_reviving_old_rows() {
        let start = Instant::now();
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut work = Progress::default();
        let update = |work: &mut Progress, token, value, now| {
            assert!(work.update(&json!({"token":token,"value":value}), now));
        };
        for token in [1, 2] {
            update(
                &mut work,
                token,
                json!({"kind":"begin","title":"Indexing"}),
                start,
            );
        }
        update(&mut work, 1, json!({"kind":"end"}), at(100));
        assert_eq!(deadline(&work, at(100)), Some(at(1600)));
        update(&mut work, 2, json!({"kind":"end"}), at(400));
        assert_eq!(deadline(&work, at(400)), Some(at(1150)));

        let rows = |work: &Progress, now| {
            Toast::layout(
                work,
                now,
                Rect::new(0, 0, 80, 20),
                None,
                None,
                &Theme::MACCHIATO,
            )
            .map_or(0, |toast| toast.rows.len())
        };
        assert_eq!(rows(&work, at(1149)), 2);
        assert_eq!(rows(&work, at(1150)), 0);
        assert_eq!(deadline(&work, at(1150)), None);
        update(
            &mut work,
            3,
            json!({"kind":"begin","title":"Rechecking"}),
            at(1200),
        );
        assert_eq!(rows(&work, at(1200)), 1);
        assert_eq!(deadline(&work, at(1200)), None);
    }
}
