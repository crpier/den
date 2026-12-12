use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Block, BorderType},
};
use unicode_segmentation::UnicodeSegmentation;

use super::{Theme, clear_overlay, paint_input, safe_text};
use crate::{
    editing::columns::{cell_width, display_width},
    workspace::{Picker, Workspace, coverage::FileCoverage},
};

pub(super) fn shade_line_number(
    buffer: &mut Buffer,
    cells: Rect,
    coverage: Option<(&FileCoverage, usize)>,
    current: bool,
    theme: &Theme,
) {
    let Some((file, ordinal)) = coverage else {
        return;
    };
    let palette = theme.exploration;
    let background = if file.seen(ordinal) {
        palette.explored_background
    } else {
        palette.unexplored_background
    };
    let foreground = if current {
        palette.current_line_number
    } else {
        palette.line_number
    };
    buffer.set_style(
        cells,
        Style::default().bg(background.into()).fg(foreground.into()),
    );
}

pub(super) fn status(
    workspace: &Workspace,
    width: usize,
    occupied: usize,
    minimum: usize,
) -> Option<String> {
    let progress = workspace.exploration_progress()?;
    let percent = format!("{}%", progress.percent());
    let spare = width.saturating_sub(occupied + 2);
    let summary = format!(
        "{percent} · {}/{} files",
        progress.visited_files, progress.total_files
    );
    if display_width(&summary, 0) <= spare {
        let detail = format!(
            "{summary} · Seen {}/{} {}",
            progress.seen,
            progress.total,
            progress.unit.label()
        );
        return Some(if display_width(&detail, 0) <= spare {
            detail
        } else {
            summary
        });
    }
    (minimum + 2 + percent.len() <= width).then_some(percent)
}

pub(super) fn paint(
    frame: &mut Frame<'_>,
    area: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Rect> {
    let title;
    let (input, detail, rows, keys, extra_keys);
    let width = area.width.min(78);
    let bordered = width >= 12 && area.height >= 5;
    let border_cells = u16::from(bordered) * 2;
    if workspace.exploration_dialog().is_none()
        && workspace.picker().is_some_and(Picker::is_exploration)
    {
        let picker = workspace.picker_mut()?;
        if area.is_empty() {
            picker.layout_results(0);
            return Some(area);
        }
        title = picker.title();
        input = picker.query_view();
        detail = picker.status();
        rows = picker.len().min(14) as u16;
        (keys, extra_keys) = picker.exploration_hints(width - border_cells)?;
    } else {
        let dialog = workspace.exploration_dialog()?;
        if area.is_empty() {
            return Some(area);
        }
        title = dialog.title();
        if let Some((target, choices)) = dialog.confirmation() {
            let decision = workspace.confirmation();
            let warming_up = workspace.confirmation_warming_up();
            let choices = if warming_up { "Esc Cancel" } else { choices };
            let (rect, visible) =
                paint_confirmation(frame, area, width, theme, title, target, choices);
            workspace.report_confirmation_drawn(decision.filter(|_| visible && !warming_up));
            return Some(rect);
        }
        input = dialog.input()?;
        detail = dialog.detail();
        rows = 0;
        keys = "Enter Start   Ctrl-c Close".into();
        extra_keys = None;
    }
    let detail_rows = u16::from(detail.is_some());
    let height = area
        .height
        .min(border_cells + 1 + detail_rows + rows + 1 + u16::from(extra_keys.is_some()));
    let (rect, content) = panel(
        frame,
        area,
        (width, height),
        theme,
        bordered.then_some(title),
    );
    let cursor = paint_input(
        frame.buffer_mut(),
        Rect {
            height: 1,
            ..content
        },
        input,
        theme,
    );
    frame.set_cursor_position(cursor);
    let mut y = content.y + 1;
    if let Some(detail) = detail
        && y < content.bottom()
    {
        frame.buffer_mut().set_stringn(
            content.x,
            y,
            safe_text(detail),
            usize::from(content.width),
            Style::default().fg(theme.overlay_muted.into()),
        );
        y += 1;
    }
    let remaining = content.bottom() - y;
    let available_hints = remaining.saturating_sub(u16::from(rows > 0));
    let hint_rows = available_hints.min(1 + u16::from(extra_keys.is_some()));
    if let Some(picker) = workspace
        .picker_mut()
        .filter(|picker| picker.is_exploration())
    {
        let capacity = usize::from(remaining.saturating_sub(hint_rows));
        for i in picker.layout_results(capacity) {
            let Some(row) = picker.label(i) else { break };
            let style = if i == picker.selection() {
                Style::default().bg(theme.picker_selection.into()).bold()
            } else {
                Style::default()
            };
            frame
                .buffer_mut()
                .set_style(Rect::new(content.x, y, content.width, 1), style);
            frame.buffer_mut().set_stringn(
                content.x,
                y,
                safe_text(row),
                usize::from(content.width),
                style,
            );
            y += 1;
        }
    }
    let style = Style::default().fg(theme.overlay_muted.into());
    if hint_rows > 0 {
        frame
            .buffer_mut()
            .set_stringn(content.x, y, keys, usize::from(content.width), style);
    }
    if let Some(keys) = extra_keys.filter(|_| hint_rows > 1) {
        frame
            .buffer_mut()
            .set_stringn(content.x, y + 1, keys, usize::from(content.width), style);
    }
    Some(rect)
}

fn panel(
    frame: &mut Frame<'_>,
    area: Rect,
    (width, height): (u16, u16),
    theme: &Theme,
    title: Option<&str>,
) -> (Rect, Rect) {
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 4,
        width,
        height,
    );
    clear_overlay(frame, rect, theme);
    let content = if let Some(title) = title {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.overlay_border.into()))
            .title(Line::from(title).centered());
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        inner
    } else {
        rect
    };
    (rect, content)
}

fn paint_confirmation(
    frame: &mut Frame<'_>,
    area: Rect,
    width: u16,
    theme: &Theme,
    title: &str,
    target: &str,
    choices: &str,
) -> (Rect, bool) {
    let target = safe_text(target);
    let choice_width = display_width(choices, 0);
    let fit = |border| {
        let content_width = usize::from(width.saturating_sub(border));
        let target_rows = usize::from(area.height.checked_sub(border + 1)?);
        (choice_width <= content_width)
            .then(|| wrap_target(&target, content_width, target_rows))
            .flatten()
    };
    let (rows, border) = if let Some(rows) = fit(2) {
        (rows, 2)
    } else if let Some(rows) = fit(0) {
        (rows, 0)
    } else {
        let (rect, _) = panel(frame, area, (width, 1), theme, None);
        let cancel = if width >= 19 {
            "Esc Cancel · Resize"
        } else if width >= 10 {
            "Esc Cancel"
        } else {
            "Esc"
        };
        frame.buffer_mut().set_stringn(
            rect.x,
            rect.y,
            cancel,
            usize::from(width),
            Style::default().fg(theme.overlay_muted.into()),
        );
        return (rect, false);
    };
    let height = rows.len() as u16 + border + 1;
    let (rect, content) = panel(
        frame,
        area,
        (width, height),
        theme,
        (border > 0).then_some(title),
    );
    for (row, text) in rows.iter().enumerate() {
        frame.buffer_mut().set_stringn(
            content.x,
            content.y + row as u16,
            *text,
            usize::from(content.width),
            Style::default(),
        );
    }
    frame.buffer_mut().set_stringn(
        content.x,
        content.bottom() - 1,
        choices,
        usize::from(content.width),
        Style::default().fg(theme.overlay_muted.into()),
    );
    (rect, true)
}

// Unlike a list row, a destructive confirmation must show the entire target.
fn wrap_target(target: &str, width: usize, height: usize) -> Option<Vec<&str>> {
    if height == 0 {
        return None;
    }
    let mut rows = Vec::new();
    let (mut start, mut cells) = (0, 0);
    for (at, grapheme) in target.grapheme_indices(true) {
        let size = cell_width(grapheme, cells);
        if size > width {
            return None;
        }
        if cells + size > width {
            rows.push(&target[start..at]);
            if rows.len() == height {
                return None;
            }
            (start, cells) = (at, 0);
        }
        cells += size;
    }
    rows.push(&target[start..]);
    Some(rows)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command, time::Instant};

    use ratatui::{Terminal, backend::TestBackend, style::Color};

    use crate::{
        document::Document,
        editing::Input,
        workspace::{CoverageTick, Effect},
    };

    use super::*;

    fn draw_buffer(workspace: &mut Workspace, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::terminal_ui::render(frame, workspace))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn draw(workspace: &mut Workspace, width: u16, height: u16) -> Vec<String> {
        draw_buffer(workspace, width, height)
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn keys(workspace: &mut Workspace, text: &str) -> Option<Effect> {
        text.chars()
            .filter_map(|key| {
                workspace.handle(match key {
                    '\n' => Input::Enter,
                    '\x1b' => Input::Escape,
                    _ => Input::Char(key),
                })
            })
            .last()
    }

    #[test]
    fn source_number_shading_is_opt_in_and_limited_to_the_active_exploration() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.txt");
        fs::write(&path, "zero\none").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\nV xv\x1b");
        let before = draw_buffer(&mut workspace, 26, 8);
        assert_eq!(
            before[(0, 0)].fg,
            Theme::MACCHIATO.current_line_number.into()
        );
        assert_eq!(before[(0, 1)].fg, Theme::MACCHIATO.line_number.into());
        for row in 0..2 {
            assert_eq!(before[(0, row)].bg, Theme::MACCHIATO.background.into());
        }

        keys(&mut workspace, " x");
        assert!(
            workspace
                .prefix_suggestions(workspace.prefix_deadline().unwrap())
                .iter()
                .any(|hint| hint.starts_with("Space xs "))
        );
        keys(&mut workspace, "s");
        assert!(workspace.take_feedback().is_empty());
        keys(&mut workspace, "V");
        let shown = draw_buffer(&mut workspace, 26, 8);
        assert_eq!(shown[(0, 0)].fg, Color::Rgb(0xe2, 0xe5, 0xfc));
        assert_eq!(shown[(0, 1)].fg, Color::Rgb(0xa3, 0xa9, 0xc1));
        assert_eq!(shown[(0, 0)].bg, Color::Rgb(0x29, 0x3c, 0x40));
        assert_eq!(shown[(0, 1)].bg, Color::Rgb(0x63, 0x48, 0x32));
        for row in 0..2 {
            assert_eq!(shown[(0, row)].symbol(), before[(0, row)].symbol());
            assert_eq!(shown[(0, row)].modifier, before[(0, row)].modifier);
            assert_eq!(shown[(1, row)], before[(1, row)]);
        }
        assert_eq!(shown[(2, 0)].symbol(), "z");
        assert_eq!(shown[(2, 0)].bg, Theme::MACCHIATO.selection.into());

        keys(&mut workspace, "\x1b xp");
        workspace.take_feedback();
        let paused = draw_buffer(&mut workspace, 26, 8);
        assert_eq!(&paused.content[..52], &before.content[..52]);
        keys(&mut workspace, " xp");
        workspace.take_feedback();
        let resumed = draw_buffer(&mut workspace, 26, 8);
        assert_eq!(resumed[(0, 0)], shown[(0, 0)]);
        assert_eq!(resumed[(0, 1)], shown[(0, 1)]);
        let outside = root.path().join("outside.txt");
        fs::write(&outside, "quartz\nstay").unwrap();
        draw_buffer(&mut workspace, 64, 8);
        let Some(Effect::Open(open)) =
            keys(&mut workspace, &format!(":vsplit {}\n", outside.display()))
        else {
            panic!("expected a split with an out-of-scope file");
        };
        workspace.finish_open(open.read(None));
        workspace.take_feedback();
        let split = draw_buffer(&mut workspace, 64, 8);
        let quartz = split
            .content
            .iter()
            .position(|cell| cell.symbol() == "q")
            .unwrap();
        let y = (quartz / 64) as u16;
        let x = (quartz % 64) as u16 - 2;
        assert_eq!(split[(0, y)].bg, shown[(0, 0)].bg);
        assert_eq!(
            split[(x, y)].fg,
            Theme::MACCHIATO.current_line_number.into()
        );
        assert_eq!(split[(x, y + 1)].fg, Theme::MACCHIATO.line_number.into());
        for row in y..y + 2 {
            assert_eq!(split[(x, row)].bg, Theme::MACCHIATO.background.into());
        }

        keys(&mut workspace, ":coverage show\n");
        assert!(workspace.take_feedback().is_empty());
        let hidden = draw_buffer(&mut workspace, 64, 8);
        assert_eq!(hidden[(0, y)], before[(0, 0)]);
        assert_eq!(hidden[(x, y)], split[(x, y)]);
        assert_eq!(hidden[(x, y + 1)], split[(x, y + 1)]);
    }

    #[test]
    fn wrapped_source_shading_connects_numbered_rows_and_continuations() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.md");
        fs::write(&path, "abcdefghijklmnopqrstuvwx\nunvisited").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\nV xv\x1b xs");
        let buffer = draw_buffer(&mut workspace, 12, 8);
        let theme = Theme::MACCHIATO;
        for (row, label, first_letter) in
            [(0, "1", "a"), (1, " ", "k"), (2, " ", "u"), (3, "1", "u")]
        {
            let background = if row < 3 {
                theme.exploration.explored_background
            } else {
                theme.exploration.unexplored_background
            };
            assert_eq!(buffer[(0, row)].symbol(), label);
            assert_eq!(buffer[(0, row)].bg, background.into());
            assert_eq!(buffer[(1, row)].symbol(), " ");
            assert_eq!(buffer[(1, row)].bg, theme.background.into());
            assert_eq!(buffer[(2, row)].symbol(), first_letter);
        }
    }

    #[tokio::test]
    async fn source_shading_includes_number_padding_but_excludes_git_signs() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.txt");
        git(root.path(), &["init", "-q"]);
        for (line_count, sign_x) in [(2, 1), (12, 2)] {
            let tail = "\none".repeat(line_count - 1);
            fs::write(&path, format!("before{tail}")).unwrap();
            git(root.path(), &["add", "--", "scope.txt"]);
            fs::write(&path, format!("after{tail}")).unwrap();
            let mut workspace = Workspace::open(&path).unwrap();
            let refresh = workspace
                .git_refresh(workspace.git_snapshot().unwrap())
                .unwrap();
            workspace.finish_git_refresh(refresh.run().await);
            keys(&mut workspace, ":coverage\nV xv\x1b");
            let before = draw_buffer(&mut workspace, 26, 8);
            assert_eq!(before[(sign_x, 0)].symbol(), "┃");
            assert_eq!(before[(sign_x, 0)].fg, Theme::MACCHIATO.git.changed.into());
            keys(&mut workspace, " xs");
            let shown = draw_buffer(&mut workspace, 26, 8);
            assert_eq!(shown[(sign_x, 0)], before[(sign_x, 0)]);
            assert_eq!(shown[(sign_x + 1, 0)], before[(sign_x + 1, 0)]);
            assert_eq!(shown[(sign_x, 1)], before[(sign_x, 1)]);
            assert_eq!(shown[(0, 0)].symbol(), "1");
            let palette = Theme::MACCHIATO.exploration;
            for x in 0..sign_x {
                assert_eq!(shown[(x, 0)].symbol(), before[(x, 0)].symbol());
                assert_eq!(shown[(x, 0)].fg, palette.current_line_number.into());
                assert_eq!(shown[(x, 0)].bg, palette.explored_background.into());
                assert_eq!(shown[(x, 0)].modifier, before[(x, 0)].modifier);
                assert_eq!(shown[(x, 1)].symbol(), before[(x, 1)].symbol());
                assert_eq!(shown[(x, 1)].fg, palette.line_number.into());
                assert_eq!(shown[(x, 1)].bg, palette.unexplored_background.into());
            }
        }
    }

    #[test]
    fn exploration_overlay_has_action_hints_and_keeps_the_status_row() {
        let mut workspace = Workspace::new(Document::from_text("source"));
        keys(&mut workspace, " xx");
        let rows = draw(&mut workspace, 80, 18);
        assert!(rows.iter().any(|row| row.contains("Explorations")));
        assert!(rows.iter().any(|row| row.contains("Enter Start/resume")));
        assert!(
            rows.iter()
                .any(|row| row.contains("Ctrl-r Reset") && row.contains("Ctrl-d Delete"))
        );
        assert!(rows.last().unwrap().contains("INSERT"));
        assert!(!rows.last().unwrap().contains("Enter Start/resume"));
    }

    #[test]
    fn duplicate_saved_sets_and_both_confirmation_targets_are_visible_at_42_columns() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.txt");
        fs::write(&path, "zero\none").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\n:coverage\n xx");
        let rows = draw(&mut workspace, 42, 11);
        let tags: Vec<_> = rows
            .iter()
            .filter_map(|row| {
                let (tag, _) = row.split_once(" File · scope.txt")?;
                Some(tag[tag.find('#')?..].to_owned())
            })
            .collect();
        assert_eq!(tags.len(), 2, "{rows:?}");
        assert_ne!(tags[0], tags[1]);
        assert!(rows.iter().any(|row| row.contains("Enter Start/resume")));
        assert!(
            rows.iter()
                .any(|row| row.contains("Ctrl-r Reset") && row.contains("Ctrl-d Delete"))
        );
        for (key, verb) in [('r', "Reset"), ('d', "Delete")] {
            workspace.handle(Input::Down);
            workspace.handle(Input::Control(key));
            let rows = draw(&mut workspace, 42, 11);
            assert!(
                rows.iter()
                    .any(|row| row.contains(&format!("{} File · scope.txt", tags[1]))),
                "{rows:?}"
            );
            assert!(
                rows.iter()
                    .any(|row| row.contains(&format!("Esc Cancel · Enter {verb}"))),
                "{rows:?}"
            );
            workspace.handle(Input::Escape);
        }
    }

    #[test]
    fn destructive_exploration_confirmation_refuses_before_paint_and_when_clipped() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.txt");
        fs::write(&path, "zero\none").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\n xv xx");
        draw(&mut workspace, 42, 11);
        workspace.handle(Input::Control('r'));
        workspace.handle(Input::Enter); // Confirmation has not been painted at all.
        assert_eq!(
            workspace.coverage_status().as_deref(),
            Some("Seen 2/2 lines")
        );
        for (width, height) in [(42, 2), (23, 11)] {
            let rows = draw(&mut workspace, width, height);
            assert!(
                rows.iter().any(|row| row.contains("Esc Cancel")),
                "{rows:?}"
            );
            assert!(
                !rows.iter().any(|row| row.contains("Enter Reset")),
                "{rows:?}"
            );
            workspace.handle(Input::Enter);
            assert_eq!(
                workspace.coverage_status().as_deref(),
                Some("Seen 2/2 lines")
            );
        }
        draw(&mut workspace, 42, 11);
        workspace.handle(Input::Enter);
        assert_eq!(
            workspace.coverage_status().as_deref(),
            Some("Seen 0/2 lines")
        );

        workspace.handle(Input::Control('d'));
        draw(&mut workspace, 42, 11);
        draw(&mut workspace, 42, 2); // A resize revokes a previously visible choice.
        workspace.handle(Input::Enter);
        assert!(workspace.coverage_status().is_some());
        draw(&mut workspace, 42, 11);
        workspace.handle(Input::Enter);
        assert!(workspace.coverage_status().is_none());
    }

    #[test]
    fn source_status_selects_detail_summary_percent_or_nothing_at_width_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scope.txt");
        fs::write(&path, "zero\none").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\nV xv\x1b");

        // Counts must fit beside the full filename; only the percentage can
        // use the room recovered by shortening it.
        for (width, expected) in [
            (54, Some("50% · 1/1 files · Seen 1/2 lines")),
            (53, Some("50% · 1/1 files")),
            (37, Some("50% · 1/1 files")),
            (36, Some("50%")),
            (15, Some("50%")),
            (14, None),
        ] {
            assert_eq!(status(&workspace, width, 20, 10).as_deref(), expected);
        }

        keys(&mut workspace, ":coverage status\n");
        assert_eq!(workspace.take_feedback(), "Exploration: Seen 1/2 lines");
        keys(&mut workspace, " xp");
        assert_eq!(workspace.take_feedback(), "Exploration paused");
        assert_eq!(status(&workspace, 54, 20, 10), None);
        keys(&mut workspace, ":coverage status\n");
        assert_eq!(workspace.take_feedback(), "No exploration in progress");
        keys(&mut workspace, " xp");
        assert_eq!(workspace.take_feedback(), "Exploration: Seen 1/2 lines");
        assert_eq!(
            status(&workspace, 54, 20, 10).as_deref(),
            Some("50% · 1/1 files · Seen 1/2 lines")
        );
    }

    #[test]
    fn narrow_source_status_keeps_progress_dirty_filename_pending_key_and_position() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("long-exploration-source-name.txt");
        fs::write(&path, "zero\none").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        keys(&mut workspace, ":coverage\ni!\x1bV xv\x1b[");
        let rows = draw(&mut workspace, 42, 11);
        let status = rows.last().unwrap();
        assert!(status.contains("name.txt [+]  50%"), "{status:?}");
        assert!(status.ends_with("[ 1:1"), "{status:?}");
        assert_eq!(status.matches('%').count(), 1);
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn staged_diff_status_keeps_percentage_and_file_count_before_row_detail() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        git(
            root.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        );
        let a = root.path().join("a.txt");
        fs::write(&a, "one\n").unwrap();
        fs::write(root.path().join("b.txt"), "row\n".repeat(8)).unwrap();
        git(root.path(), &["add", "."]);
        let mut workspace = Workspace::open(&a).unwrap();
        let Some(Effect::GitDiff(open)) = keys(&mut workspace, ":gitdiffall --staged --no-tree\n")
        else {
            panic!("expected a staged diff request");
        };
        workspace.finish_git_diff(open.run().await);
        keys(&mut workspace, " xxopen git comparison\n");
        let now = Instant::now();
        let scan = workspace.next_coverage_scan(now).0.unwrap();
        workspace.finish_coverage_scan(scan.run().await, now);
        if let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() {
            workspace.finish_git_diff(open.run().await);
        }
        keys(&mut workspace, " xv");
        let Some(Effect::GitDiff(next)) = keys(&mut workspace, "]f") else {
            panic!("expected the second file in the staged diff");
        };
        workspace.finish_git_diff(next.run().await);
        let mut now = now;
        for movement in ["j", "2j"] {
            draw(&mut workspace, 108, 24);
            keys(&mut workspace, movement);
            let CoverageTick::Wait(at) = workspace.tick_coverage(now) else {
                panic!("expected a dwell after {movement}");
            };
            assert_eq!(workspace.tick_coverage(at), CoverageTick::Changed);
            now = at;
        }
        let wide = draw(&mut workspace, 108, 24);
        let status = wide.last().unwrap();
        assert!(
            status.contains("88% · 2/2 files · Seen 8/9 changed rows"),
            "{status:?}"
        );
        assert_eq!(status.matches('%').count(), 1);
        let narrow = draw(&mut workspace, 42, 11);
        let status = narrow.last().unwrap();
        assert!(
            status.contains("88%") && !status.contains("Seen"),
            "{status:?}"
        );
        assert_eq!(status.matches('%').count(), 1);

        keys(&mut workspace, ":coverage status\n");
        assert_eq!(
            workspace.take_feedback(),
            "Exploration: Seen 8/9 changed rows · 2/2 files visited"
        );
    }

    #[test]
    fn short_overlay_uses_the_only_available_row_for_the_input() {
        let mut workspace = Workspace::new(Document::from_text(""));
        for key in " xx".chars() {
            workspace.handle(Input::Char(key));
        }
        let mut terminal = Terminal::new(TestBackend::new(5, 1)).unwrap();
        terminal
            .draw(|frame| {
                assert_eq!(
                    paint(frame, frame.area(), &mut workspace, &Theme::MACCHIATO),
                    Some(Rect::new(0, 0, 5, 1))
                );
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer().content[0].symbol(), ">");
    }
}
