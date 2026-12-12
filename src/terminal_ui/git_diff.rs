use super::{Document, DocumentStyle, DocumentView, Theme, Viewport, picker, safe_text};
pub(super) use crate::workspace::coverage::diff::WorkingRow;
use crate::workspace::{
    DiffChange, DiffContextLine, DiffLine, DiffViewer, PreviewContent, Workspace,
    coverage::{
        FileCoverage,
        diff::{ReviewSpec, display_changes, working_rows},
    },
    diff_visible_lines,
};
use ratatui::{Frame, layout::Position};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
};
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn stage_review(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    rows: &[String],
    offset: usize,
    fits: bool,
) -> Rect {
    use ratatui::{
        text::Line,
        widgets::{Block, Paragraph, Wrap},
    };
    let width = area.width.min(96);
    let height = area.height.min(22);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 4,
        width,
        height,
    );
    super::clear_overlay(frame, rect, theme);
    if !fits {
        let hint = if width >= 28 {
            "Resize or Esc to cancel"
        } else {
            "Resize or Esc"
        };
        let mut notice = Paragraph::new(hint);
        if width >= 15 && height >= 3 {
            notice = notice.block(
                Block::bordered().border_style(Style::default().fg(theme.overlay_border.into())),
            );
        }
        frame.render_widget(notice, rect);
        return rect;
    }
    let header = if width >= 43 {
        "s Stage saved · Esc Cancel · j/k Scroll"
    } else {
        "s Stage saved · Esc Cancel"
    };
    let header = Line::from(header).style(Style::default().fg(theme.overlay_border.into()));
    let body = rows
        .iter()
        .skip(offset)
        .take(usize::from(height))
        .map(|row| Line::from(safe_text(row)));
    frame.render_widget(
        Paragraph::new(std::iter::once(header).chain(body).collect::<Vec<_>>())
            .wrap(Wrap { trim: false })
            .block(
                Block::bordered()
                    .border_style(Style::default().fg(theme.overlay_border.into()))
                    .title(format!(
                        " Stage all from disk · {}/{} ",
                        offset + 1,
                        rows.len()
                    )),
            ),
        rect,
    );
    rect
}

pub(super) fn paint(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &DiffViewer,
    coverage: Option<&FileCoverage>,
    focused: bool,
    theme: &Theme,
) -> Option<Position> {
    if area.is_empty() {
        return None;
    }
    let (tree, split) = viewer.layout(area.width);
    let mut region = area;
    let tree_cursor = if tree != 0 {
        let cursor = paint_tree(
            buffer,
            Rect::new(area.x, area.y, tree, area.height),
            viewer,
            focused && viewer.tree_focus,
            theme,
        );
        divider(buffer, area.x + tree, area.y, area.bottom(), theme);
        region.x += tree + 1;
        region.width -= tree + 1;
        cursor
    } else {
        None
    };
    let accent = Style::default().fg(theme.overlay_border.into());
    let spec = viewer.review_spec();
    let Some(file) = &viewer.data.selected else {
        let title = if viewer.data.changes.is_empty() {
            empty_review(&spec)
        } else {
            "No file selected"
        };
        put(buffer, region, 0, title, accent);
        return tree_cursor;
    };
    let name = file
        .path
        .strip_prefix(&viewer.data.root)
        .unwrap_or(&file.path)
        .to_string_lossy();
    let source = if file.live {
        "Live buffer"
    } else {
        "Working tree"
    };
    let conflict = file.conflict.map(|side| {
        let absent = if !side.present && file.hunks.is_ok() {
            " (absent)"
        } else {
            ""
        };
        format!("Conflict: {}{absent}", side.stage.label())
    });
    let (baseline, source) = review_labels(&spec, conflict, source);
    let old_name = file.rename_from.as_ref().map(|old| {
        old.strip_prefix(&viewer.data.root)
            .unwrap_or(old)
            .to_string_lossy()
    });
    let name = safe_text(&name);
    if split {
        let (left, right) = columns(region);
        put(
            buffer,
            left,
            0,
            &format!(
                "{baseline} · {}",
                old_name
                    .as_ref()
                    .map_or_else(|| name.clone(), |old| safe_text(old))
            ),
            accent,
        );
        put(buffer, right, 0, &format!("{source} · {name}"), accent);
        divider(buffer, left.right(), region.y, region.bottom(), theme);
    } else {
        put(
            buffer,
            region,
            0,
            &old_name.map_or_else(
                || format!("{baseline} → {source} · {name}"),
                |old| format!("Rename · {} → {name}", safe_text(&old)),
            ),
            accent,
        );
    }
    match &file.hunks {
        Err(error) => {
            put(buffer, region, 1, &safe_text(error), accent);
            return tree_cursor;
        }
        Ok(hunks) if hunks.is_empty() => {
            let message = match spec {
                ReviewSpec::Staged => "No staged text changes",
                ReviewSpec::Unstaged if file.conflict.is_some() => {
                    "No text differences against this stage"
                }
                ReviewSpec::Unstaged => "No unstaged text changes",
                ReviewSpec::Commit(_) | ReviewSpec::Compare(_) => {
                    "No text changes in this comparison"
                }
            };
            put(buffer, region, 1, message, accent);
            return tree_cursor;
        }
        Ok(_) => {}
    }
    let mut y = 1;
    let mut ordinal_base = coverage.map_or(0, |_| {
        viewer
            .hunks()
            .iter()
            .take(viewer.hunk)
            .map(|h| h.old.len() + h.new.len())
            .sum()
    });
    for (number, hunk) in viewer.hunks().iter().enumerate().skip(viewer.hunk) {
        let lines = diff_visible_lines(hunk, split);
        let first = if number == viewer.hunk {
            viewer.offset.min(lines)
        } else {
            0
        };
        for row in first..=lines {
            if y >= region.height {
                return tree_cursor;
            }
            if row == 0 {
                put(
                    buffer,
                    region,
                    y,
                    &safe_text(&hunk.header),
                    Style::default()
                        .fg(theme.picker_muted.into())
                        .bg(theme.overlay_background.into()),
                );
                y += 1;
                continue;
            }
            let n = row - 1;
            let after_start = lines - hunk.after.len();
            if let Some(context) = hunk
                .before
                .get(n)
                .or_else(|| n.checked_sub(after_start).and_then(|i| hunk.after.get(i)))
            {
                paint_context(buffer, region, y, context, split, viewer.horizontal, theme);
                y += 1;
                continue;
            }
            let n = n - hunk.before.len();
            let (removed, added) = display_changes(hunk, ordinal_base, row, split);
            let removed_dot = unseen(coverage, removed);
            let added_dot = unseen(coverage, added);
            if split {
                let (left, right) = columns(region);
                let old = hunk.old.get(n);
                let new = hunk.new.get(n);
                paint_side(
                    buffer,
                    left,
                    y,
                    (old, new),
                    (false, removed_dot),
                    viewer.horizontal,
                    theme,
                );
                paint_side(
                    buffer,
                    right,
                    y,
                    (new, old),
                    (true, added_dot),
                    viewer.horizontal,
                    theme,
                );
            } else if let Some(line) = hunk.old.get(n) {
                paint_side(
                    buffer,
                    region,
                    y,
                    (Some(line), hunk.new.get(n)),
                    (false, removed_dot),
                    viewer.horizontal,
                    theme,
                );
            } else {
                let n = n - hunk.old.len();
                paint_side(
                    buffer,
                    region,
                    y,
                    (hunk.new.get(n), hunk.old.get(n)),
                    (true, added_dot),
                    viewer.horizontal,
                    theme,
                );
            }
            y += 1;
        }
        ordinal_base += hunk.old.len() + hunk.new.len();
    }
    tree_cursor
}

fn unseen(coverage: Option<&FileCoverage>, ordinal: Option<usize>) -> bool {
    coverage
        .zip(ordinal)
        .is_some_and(|(file, row)| !file.seen(row))
}

fn review_labels(spec: &ReviewSpec, conflict: Option<String>, source: &str) -> (String, String) {
    match spec {
        ReviewSpec::Unstaged => conflict.map_or_else(
            || ("Index".into(), source.into()),
            |label| (label, format!("{source} (read-only)")),
        ),
        ReviewSpec::Staged => ("HEAD".into(), "Index (read-only)".into()),
        ReviewSpec::Commit(commit) => {
            let name = safe_text(commit);
            let label = if name.len() >= 12 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
                &name[..12]
            } else {
                &name
            };
            (
                format!("Parent of {label}"),
                format!("Commit {label} (read-only)"),
            )
        }
        ReviewSpec::Compare(range) => {
            if let Some((left, right)) = range.split_once("...") {
                (
                    format!("Merge base: {} and {}", safe_text(left), safe_text(right)),
                    format!("{} (read-only)", safe_text(right)),
                )
            } else if let Some((left, right)) = range.split_once("..") {
                (safe_text(left), format!("{} (read-only)", safe_text(right)))
            } else {
                (
                    "Comparison".into(),
                    format!("{} (read-only)", safe_text(range)),
                )
            }
        }
    }
}

fn empty_review(spec: &ReviewSpec) -> &'static str {
    match spec {
        ReviewSpec::Unstaged => "No unstaged changes",
        ReviewSpec::Staged => "No staged changes",
        ReviewSpec::Commit(_) => "No changes in this commit",
        ReviewSpec::Compare(_) => "No changes in this comparison",
    }
}

pub(super) fn paint_reader(
    frame: &mut Frame,
    pane: Rect,
    caret: Option<Position>,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Rect> {
    let stale = workspace.preview_origin_changed();
    let preview = workspace.preview.as_mut()?;
    let PreviewContent::ComparisonHunk { index, total, hunk } = &preview.content else {
        return None;
    };
    let top = preview.cursor.focused.then(|| {
        // A focused reader fills the comparison rect, with a header unless
        // only one row fits. Use the same geometry as the preview renderer.
        let rows = diff_visible_lines(hunk, false);
        let height = usize::from(pane.height) - usize::from(pane.height > 1);
        preview.cursor.layout(rows, height).0
    });
    let rect = super::preview::paint_comparison_hunk(
        frame,
        pane,
        caret,
        (*index, *total, hunk),
        stale,
        &mut preview.cursor,
        theme,
    )?;
    if let Some(top) = top.filter(|_| !stale && rect.width >= 10)
        && let Some(viewer) = workspace.diff_viewer(workspace.active_pane())
        && let Some(coverage) = workspace.diff_coverage_file(viewer)
        && let Some(preview) = workspace.preview()
        && let PreviewContent::ComparisonHunk { index, hunk, .. } = &preview.content
        && let Some(index) = index.checked_sub(1)
        && viewer
            .hunks()
            .get(index)
            .is_some_and(|shown| std::sync::Arc::ptr_eq(hunk, shown))
    {
        let first = viewer.hunks()[..index]
            .iter()
            .map(|h| h.old.len() + h.new.len())
            .sum();
        let header = u16::from(rect.height > 1);
        for y in 0..rect.height - header {
            let row = top + usize::from(y);
            let (removed, added) = display_changes(hunk, first, row + 1, false);
            let line = removed
                .and_then(|i| hunk.old.get(i - first))
                .or_else(|| added.and_then(|i| hunk.new.get(i - first - hunk.old.len())));
            if unseen(Some(coverage), removed.or(added))
                && let Some(line) = line
            {
                let gap_limit = rect.width.saturating_sub(2);
                paint_dot(
                    frame.buffer_mut(),
                    rect.x,
                    rect.y + header + y,
                    gap_limit,
                    line.number,
                    theme,
                );
            }
        }
    }
    Some(rect)
}

fn columns(area: Rect) -> (Rect, Rect) {
    let left = area.width.saturating_sub(1) / 2;
    (
        Rect {
            width: left,
            ..area
        },
        Rect {
            x: area.x + left + 1,
            width: area.width.saturating_sub(left + 1),
            ..area
        },
    )
}

fn divider(buffer: &mut Buffer, x: u16, top: u16, bottom: u16, theme: &Theme) {
    for y in top..bottom {
        buffer.set_stringn(
            x,
            y,
            "│",
            1,
            Style::default().fg(theme.pane_separator.into()),
        );
    }
}

fn paint_tree(
    buffer: &mut Buffer,
    area: Rect,
    viewer: &DiffViewer,
    focused: bool,
    theme: &Theme,
) -> Option<Position> {
    let title = if focused {
        theme.overlay_border
    } else {
        theme.picker_muted
    };
    let spec = viewer.review_spec();
    put(
        buffer,
        area,
        0,
        match spec {
            ReviewSpec::Unstaged => "Changes",
            ReviewSpec::Staged => "Staged changes",
            ReviewSpec::Commit(_) => "Commit changes",
            ReviewSpec::Compare(_) => "Comparison changes",
        },
        Style::default()
            .fg(title.into())
            .add_modifier(Modifier::BOLD),
    );
    if viewer.tree_rows.is_empty() {
        put(
            buffer,
            area,
            1,
            empty_review(&spec),
            Style::default().fg(theme.picker_muted.into()),
        );
        return None;
    }
    let height = usize::from(area.height.saturating_sub(1));
    let top = viewer.tree_top(area.height);
    let mut cursor = None;
    for (row, item) in viewer.tree_rows.iter().enumerate().skip(top).take(height) {
        let y = (row - top + 1) as u16;
        let selected = row == viewer.selected_row;
        let current = viewer
            .data
            .selected
            .as_ref()
            .is_some_and(|file| item.change.is_some() && file.path == item.path);
        if selected && focused || current {
            let color = if selected && focused {
                theme.picker_selection
            } else {
                theme.overlay_background
            };
            buffer.set_style(
                Rect::new(area.x, area.y + y, area.width, 1),
                Style::default().bg(color.into()),
            );
        }
        let (badge, color) = match item.change {
            Some(DiffChange::Added) => ("+", theme.git.added),
            Some(DiffChange::Modified) => ("○", theme.git.changed),
            Some(DiffChange::Removed) => ("-", theme.git.deleted),
            Some(DiffChange::Renamed) => ("→", theme.git.changed),
            Some(DiffChange::Conflict) => ("!", theme.git.deleted),
            None => (" ", theme.foreground),
        };
        let name = viewer.tree_name(item);
        let (icon, icon_color) = if item.change.is_none() {
            (
                if item.expanded { "󰝰" } else { "󰉋" },
                Style::default().fg(theme.overlay_border.into()),
            )
        } else {
            picker::icon(&name, theme)
        };
        let indent = item
            .depth
            .saturating_mul(2)
            .min(usize::from(area.width.saturating_sub(6))) as u16;
        if selected && focused {
            cursor = Some(Position::new(area.x + indent + 2, area.y + y));
        }
        buffer.set_stringn(area.x + indent, area.y + y, icon, 1, icon_color);
        let counts = item
            .change
            .and_then(|_| viewer.data.counts.get(&item.path))
            .map(|counts| format!("+{} −{}", counts.added, counts.removed));
        let count_width = counts
            .as_ref()
            .map_or(0, |text| text.chars().count() as u16 + 1);
        let available = area.width.saturating_sub(indent + 4);
        let show_counts = count_width != 0 && available.saturating_sub(count_width) >= 8;
        let name_width = usize::from(available - if show_counts { count_width + 1 } else { 0 });
        let label =
            super::buffer_row::identity_suffix(&safe_text(&viewer.tree_label(item)), name_width);
        buffer.set_stringn(
            area.x + indent + 2,
            area.y + y,
            label,
            name_width,
            Style::default().fg(color.into()),
        );
        if let Some(counts) = counts.filter(|_| show_counts) {
            buffer.set_stringn(
                area.right() - 2 - count_width,
                area.y + y,
                counts,
                count_width as usize - 1,
                Style::default().fg(theme.picker_muted.into()),
            );
        }
        buffer.set_stringn(
            area.right() - 2,
            area.y + y,
            badge,
            1,
            Style::default().fg(color.into()),
        );
    }
    cursor
}

fn paint_context(
    buffer: &mut Buffer,
    area: Rect,
    y: u16,
    line: &DiffContextLine,
    split: bool,
    horizontal: usize,
    theme: &Theme,
) {
    let paint = |buffer: &mut Buffer, area: Rect, number| {
        if area.width == 0 {
            return;
        }
        let prefix = format!("{number:>4}   ");
        let (x, _) = buffer.set_stringn(
            area.x,
            area.y + y,
            &prefix,
            usize::from(area.width),
            Style::default().fg(theme.picker_muted.into()),
        );
        let mut skip = horizontal;
        buffer.set_stringn(
            x,
            area.y + y,
            pan(&display_text(preview_line(&line.text)), &mut skip),
            usize::from(area.right().saturating_sub(x)),
            Style::default(),
        );
    };
    if split {
        let (left, right) = columns(area);
        paint(buffer, left, line.old_number);
        paint(buffer, right, line.new_number);
    } else {
        paint(buffer, area, line.new_number);
    }
}

fn preview_line(line: &str) -> &str {
    let mut end = line.len().min(4096);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

fn display_text(text: &str) -> String {
    safe_text(&text.replace('\t', "    ").replace('\r', "␍"))
}

fn pan<'a>(text: &'a str, remaining: &mut usize) -> &'a str {
    let mut first = 0;
    for grapheme in text.graphemes(true) {
        if *remaining == 0 {
            break;
        }
        *remaining = remaining.saturating_sub(crate::editing::columns::cell_width(grapheme, 0));
        first += grapheme.len();
    }
    &text[first..]
}

fn paint_side(
    buffer: &mut Buffer,
    area: Rect,
    y: u16,
    (line, pair): (Option<&DiffLine>, Option<&DiffLine>),
    (added, dot): (bool, bool),
    mut horizontal: usize,
    theme: &Theme,
) {
    if area.width == 0 {
        return;
    }
    let Some(line) = line else {
        put(
            buffer,
            area,
            y,
            &"╱".repeat(usize::from(area.width)),
            Style::default().fg(theme.pane_separator.into()),
        );
        return;
    };
    let (sign, accent, background, inline) = if added {
        (
            '+',
            theme.git.added,
            theme.git.added_background,
            theme.git.added_inline,
        )
    } else {
        (
            '-',
            theme.git.deleted,
            theme.git.deleted_background,
            theme.git.deleted_inline,
        )
    };
    buffer.set_style(
        Rect::new(area.x, area.y + y, area.width, 1),
        Style::default().bg(background.into()),
    );
    let prefix = format!("{:>4} {sign} ", line.number);
    let (mut x, _) = buffer.set_stringn(
        area.x,
        area.y + y,
        &prefix,
        usize::from(area.width),
        Style::default().fg(accent.into()),
    );
    if dot {
        paint_dot(buffer, area.x, area.y + y, area.width, line.number, theme);
    }
    let text = preview_line(&line.text);
    let (before, changed, after) = pair.map_or((text, "", ""), |pair| {
        intraline(text, preview_line(&pair.text))
    });
    for (text, emphasis) in [(before, false), (changed, true), (after, false)] {
        let style = if emphasis {
            Style::default().bg(inline.into())
        } else {
            Style::default()
        };
        (x, _) = buffer.set_stringn(
            x,
            area.y + y,
            pan(&display_text(text), &mut horizontal),
            usize::from(area.right().saturating_sub(x)),
            style,
        );
    }
    if line.no_newline {
        buffer.set_stringn(
            x,
            area.y + y,
            pan(" [no newline]", &mut horizontal),
            usize::from(area.right().saturating_sub(x)),
            Style::default().fg(theme.picker_muted.into()),
        );
    }
}

// Preserve the line-pairing and hunk boundaries; only emphasize the differing
// span between shared grapheme prefixes/suffixes of the paired display rows.
fn intraline<'a>(line: &'a str, other: &str) -> (&'a str, &'a str, &'a str) {
    let common: usize = line
        .graphemes(true)
        .zip(other.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(s, _)| s.len())
        .sum();
    let suffix: usize = line[common..]
        .graphemes(true)
        .rev()
        .zip(other[common..].graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .map(|(s, _)| s.len())
        .sum();
    let end = line.len() - suffix;
    (&line[..common], &line[common..end], &line[end..])
}

fn put(buffer: &mut Buffer, area: Rect, y: u16, text: &str, style: Style) {
    if y < area.height && area.width != 0 {
        buffer.set_stringn(area.x, area.y + y, text, usize::from(area.width), style);
    }
}

fn paint_dot(buffer: &mut Buffer, x: u16, y: u16, width: u16, number: usize, theme: &Theme) {
    let gap = (number.max(1).ilog10() as u16 + 1).max(4);
    if gap < width {
        buffer.set_stringn(
            x + gap,
            y,
            "·",
            1,
            Style::default().fg(theme.line_number.into()),
        );
    }
}

pub(super) fn paint_working(
    frame: &mut Frame,
    area: Rect,
    viewer: &DiffViewer,
    document: &Document,
    view: &DocumentView,
    viewport: &Viewport,
    colors: DocumentStyle<'_>,
) -> Option<Position> {
    if area.is_empty() {
        return None;
    }
    let theme = colors.theme;
    let (tree, split) = viewer.layout(area.width);
    let tree_cursor = if tree != 0 {
        let cursor = paint_tree(
            frame.buffer_mut(),
            Rect::new(area.x, area.y, tree, area.height),
            viewer,
            colors.focused && viewer.tree_focus,
            theme,
        );
        divider(
            frame.buffer_mut(),
            area.x + tree,
            area.y,
            area.bottom(),
            theme,
        );
        cursor
    } else {
        None
    };
    let inset = tree + u16::from(tree != 0);
    let comparison = Rect::new(area.x + inset, area.y, area.width - inset, area.height);
    let (offset, width) = viewer.working_columns(area.width);
    let working = Rect::new(area.x + offset, area.y + 1, width, area.height - 1);
    let left = split.then(|| columns(comparison).0);
    let style = Style::default().fg(theme.overlay_border.into());
    let fresh = viewer.compared_revision == Some(document.revision());
    let Some(file) = viewer.data.selected.as_ref() else {
        return tree_cursor;
    };
    let name = safe_text(
        &file
            .path
            .strip_prefix(&viewer.data.root)
            .unwrap_or(&file.path)
            .to_string_lossy(),
    );
    let rename_from = file.rename_from.as_ref().map(|old| {
        safe_text(
            &old.strip_prefix(&viewer.data.root)
                .unwrap_or(old)
                .to_string_lossy(),
        )
    });
    let status = if !fresh {
        " · Updating…".to_owned()
    } else {
        match &file.hunks {
            Err(error) => format!(" · {}", safe_text(error)),
            Ok(hunks) if hunks.is_empty() => " · No unstaged text changes".into(),
            Ok(_) => String::new(),
        }
    };
    if let Some(left) = left {
        put(
            frame.buffer_mut(),
            left,
            0,
            &format!("Index · {}", rename_from.as_deref().unwrap_or(&name)),
            style,
        );
        divider(
            frame.buffer_mut(),
            left.right(),
            left.y,
            left.bottom(),
            theme,
        );
    }
    put(
        frame.buffer_mut(),
        Rect::new(working.x, area.y, working.width, 1),
        0,
        &match (split, rename_from) {
            (true, _) => format!("Live buffer · {name}{status}"),
            (false, Some(old)) => format!("Rename · {old} → {name}{status}"),
            (false, None) => format!("Index → Live buffer · {name}{status}"),
        },
        style,
    );
    if working.is_empty() {
        return tree_cursor;
    }
    let hunks = if fresh { viewer.hunks() } else { &[] };
    let rows = working_rows(
        document,
        view,
        viewport,
        hunks,
        split,
        usize::from(working.height),
        colors.coverage.is_some(),
    );
    if fresh {
        let old_area = left.unwrap_or(comparison);
        let old_area = Rect::new(
            old_area.x,
            old_area.y + 1,
            old_area.width,
            old_area.height - 1,
        );
        for (y, row) in rows.iter().enumerate() {
            if (split || row.working.is_none())
                && let Some(number) = row.old
            {
                if let Some(line) = file.index_lines.get(number) {
                    let body = display_text(preview_line(line));
                    let old_changed = row.old_changed;
                    let color = if old_changed {
                        theme.git.deleted
                    } else {
                        theme.line_number
                    };
                    let rect = Rect::new(old_area.x, old_area.y + y as u16, old_area.width, 1);
                    if old_changed {
                        frame.buffer_mut().set_style(
                            rect,
                            Style::default().bg(theme.git.deleted_background.into()),
                        );
                    }
                    let prefix =
                        format!("{:>4} {} ", number + 1, if old_changed { '-' } else { ' ' });
                    let (x, _) = frame.buffer_mut().set_stringn(
                        rect.x,
                        rect.y,
                        prefix,
                        usize::from(rect.width),
                        Style::default().fg(color.into()),
                    );
                    if unseen(colors.coverage, row.removed) {
                        paint_dot(
                            frame.buffer_mut(),
                            rect.x,
                            rect.y,
                            rect.width,
                            number + 1,
                            theme,
                        );
                    }
                    frame.buffer_mut().set_stringn(
                        x,
                        rect.y,
                        body,
                        usize::from(rect.right().saturating_sub(x)),
                        Style::default(),
                    );
                }
            } else if split && (row.changed || row.working.is_none()) {
                let gap = if row.working.is_none() {
                    working
                } else {
                    old_area
                };
                put(
                    frame.buffer_mut(),
                    gap,
                    y as u16,
                    &"╱".repeat(usize::from(gap.width)),
                    Style::default().fg(theme.pane_separator.into()),
                );
            }
            if split && row.working.is_none() && row.old.is_some() {
                put(
                    frame.buffer_mut(),
                    working,
                    y as u16,
                    &"╱".repeat(usize::from(working.width)),
                    Style::default().fg(theme.pane_separator.into()),
                );
            }
        }
    }
    let focused = colors.focused && !viewer.tree_focus;
    let coverage = colors.coverage;
    super::paint_document(
        frame.buffer_mut(),
        working,
        document,
        view,
        viewport,
        DocumentStyle {
            coverage: None,
            focused,
            ..colors
        },
        Some(&rows),
    );
    if viewport.gutter <= working.width {
        for (y, row) in rows.iter().enumerate() {
            if unseen(coverage, row.added) {
                frame.buffer_mut().set_stringn(
                    working.x + viewport.gutter - 1,
                    working.y + y as u16,
                    "·",
                    1,
                    Style::default().fg(theme.line_number.into()),
                );
            }
        }
    }
    if !focused {
        return tree_cursor;
    }
    let (column, base) = viewport.caret?;
    let y = rows
        .iter()
        .position(|row| row.working == Some(usize::from(base)))?;
    Some(Position::new(working.x + column, working.y + y as u16))
}
