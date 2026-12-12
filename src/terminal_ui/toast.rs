//! One transient, non-interactive notification above the editor chrome.
use super::{Frame, Position, Rect, Style, Theme, clear_overlay, display_width};
use ratatui::widgets::{Block, Padding, Paragraph, Wrap};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Coaching,
    Feedback,
    PiQuestion { generation: u64, sequence: u64 },
}

pub(super) struct Toast {
    text: String,
    deadline: Instant,
    pub(super) kind: Kind,
}

impl Toast {
    pub(super) fn new(text: String, kind: Kind, now: Instant, lifetime: Duration) -> Self {
        Self {
            text,
            kind,
            deadline: now + lifetime,
        }
    }

    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(super) fn text_at(&self, now: Instant) -> Option<&str> {
        (now < self.deadline).then_some(&self.text)
    }
}

pub(super) fn command_feedback(feedback: String, tip: Option<&str>, now: Instant) -> Option<Toast> {
    let (text, kind) = match (feedback.is_empty(), tip) {
        (true, Some(tip)) => (tip.to_owned(), Kind::Coaching),
        (true, None) => return None,
        (false, Some(tip)) => (format!("{feedback} · {tip}"), Kind::Feedback),
        (false, None) => (feedback, Kind::Feedback),
    };
    Some(Toast::new(text, kind, now, Duration::from_secs(4)))
}

pub(super) fn area(
    body: Rect,
    caret: Option<Position>,
    protected: [Option<Rect>; 2],
    text: &str,
    pictures: &[super::pictures::Placement],
) -> Option<Rect> {
    let cells = text.lines().map(|line| display_width(line, 0)).max()?;
    if cells == 0 || body.width < 18 {
        return None;
    }
    let width = (cells.saturating_add(4).min(52) as u16).min(body.width - 2);
    let height = if text.contains('\n') {
        (text.lines().count() as u16 + 2)
            .min(body.height.saturating_sub(2))
            .max(3)
    } else if cells <= usize::from(width - 4) {
        3
    } else {
        5
    };
    if body.height < height + 2 {
        return None;
    }
    let top = body.y + 1;
    let bottom = body.bottom() - height - 1;
    let positions = [top]
        .into_iter()
        .chain((!pictures.is_empty() && bottom != top).then_some(bottom));
    positions
        .flat_map(|y| {
            [body.right() - width - 1, body.x + 1].map(|x| Rect::new(x, y, width, height))
        })
        .find(|rect| {
            !caret.is_some_and(|position| rect.contains(position))
                && !protected
                    .into_iter()
                    .flatten()
                    .any(|overlay| rect.intersects(overlay))
                && !pictures.iter().any(|picture| rect.intersects(picture.rect))
        })
}

pub(super) fn paint(frame: &mut Frame, rect: Rect, text: &str, theme: &Theme) {
    clear_overlay(frame, rect, theme);
    let content = if text.contains('\n') {
        Paragraph::new(text)
    } else {
        Paragraph::new(text).wrap(Wrap { trim: true })
    };
    frame.render_widget(
        content.block(
            Block::bordered()
                .padding(Padding::horizontal(1))
                .border_style(Style::default().fg(theme.overlay_border.into())),
        ),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_command_feedback_and_its_shortcut_share_one_toast() {
        let now = Instant::now();
        let toast = command_feedback(
            "Pi will compact after pending work".into(),
            Some("Tip: Space pC requests compaction"),
            now,
        )
        .unwrap();
        assert!(toast.kind == Kind::Feedback);
        assert_eq!(
            toast.text_at(now),
            Some("Pi will compact after pending work · Tip: Space pC requests compaction")
        );
    }

    #[test]
    fn toast_expires_at_its_deadline() {
        let start = Instant::now();
        for lifetime in [Duration::from_millis(750), Duration::from_secs(4)] {
            let toast = Toast::new("Example".into(), Kind::Coaching, start, lifetime);
            assert_eq!(toast.deadline(), start + lifetime);
            assert_eq!(toast.text_at(start), Some("Example"));
            assert_eq!(
                toast.text_at(toast.deadline() - Duration::from_millis(1)),
                Some("Example")
            );
            assert_eq!(toast.text_at(toast.deadline()), None);
        }
    }
}
