use super::{
    Document, DocumentStyle, DocumentView, Theme, Viewport, coverage::shade_line_number, picker,
    safe_text,
};
pub(super) use crate::workspace::coverage::diff::WorkingRow;
use crate::workspace::{
    DiffChange, DiffHunk, DiffLine, DiffViewer, PatchKind, PatchText, PreviewContent, Workspace,
    coverage::{
        FileCoverage,
        diff::{ReviewSpec, working_rows},
    },
    modal_target::ModalTarget,
    review_gutter,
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
    let (tree, _) = viewer.layout(area.width);
    let split = viewer.snapshot_splits(area.width);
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
    if split && region.height > 1 {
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
    } else if region.height > 1 {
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
    let patch = viewer.snapshot.as_ref()?;
    let header = u16::from(region.height > 1);
    let cursor = paint_patch(
        buffer,
        Rect::new(
            region.x,
            region.y + header,
            region.width,
            region.height - header,
        ),
        viewer.hunks(),
        patch,
        PatchPaint {
            coverage,
            first: 0,
            split,
            focused: focused && !viewer.tree_focus,
            theme,
        },
    );
    tree_cursor.or(cursor)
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
    workspace: &Workspace,
    theme: &Theme,
) -> Option<Position> {
    let stale = workspace.preview_origin_changed();
    let preview = workspace.preview()?;
    let PreviewContent::ComparisonHunk { index, total, hunk } = &preview.content else {
        return None;
    };
    let reader = preview.comparison.as_ref()?;
    let (index, total) = (*index, *total);
    if pane.is_empty() {
        return None;
    }
    let coverage = (!stale && workspace.show_coverage_shading())
        .then(|| workspace.diff_viewer(workspace.active_pane()))
        .flatten()
        .and_then(|viewer| {
            let at = index.checked_sub(1)?;
            if !std::sync::Arc::ptr_eq(viewer.hunks().get(at)?, hunk) {
                return None;
            }
            let first = viewer.hunks()[..at]
                .iter()
                .map(|h| h.old.len() + h.new.len())
                .sum();
            let file = workspace.diff_coverage_file(viewer)?;
            Some((file, first))
        });
    let header = u16::from(pane.height > 1);
    frame.render_widget(ratatui::widgets::Clear, pane);
    frame.buffer_mut().set_style(
        pane,
        Style::default()
            .fg(theme.overlay_foreground.into())
            .bg(theme.overlay_background.into()),
    );
    if header > 0 {
        let label = if stale {
            "read-only snapshot"
        } else {
            "read-only"
        };
        put(
            frame.buffer_mut(),
            pane,
            0,
            &format!(
                "Hunk {index}/{total} · {label} · {}/{}",
                reader.buffer.cursor_line() + 1,
                reader.rows.len()
            ),
            Style::default().fg(theme.overlay_border.into()),
        );
    }
    paint_patch(
        frame.buffer_mut(),
        Rect::new(pane.x, pane.y + header, pane.width, pane.height - header),
        std::slice::from_ref(hunk),
        reader,
        PatchPaint {
            coverage: coverage.map(|(coverage, _)| coverage),
            first: coverage.map_or(0, |(_, first)| first),
            split: false,
            focused: true,
            theme,
        },
    )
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
    let top = viewer.tree.view.top_line;
    let text = TextPaint::new(&viewer.tree, focused, theme);
    let mut cursor = None;
    for (row, item) in viewer.tree_rows.iter().enumerate().skip(top).take(height) {
        let y = (row - top + 1) as u16;
        let selected = row == viewer.tree_row();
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
        let (start, name_width, count_width) = viewer.tree_label_columns(item, area.width);
        buffer.set_stringn(area.x + start - 2, area.y + y, icon, 1, icon_color);
        let label_area = Rect::new(area.x + start, area.y + y, name_width, 1);
        let style = Style::default().fg(color.into());
        if focused {
            text.line(buffer, label_area, row, style, None);
        } else {
            let label = super::buffer_row::identity_suffix(
                &safe_text(&viewer.tree_label(item)),
                usize::from(name_width),
            );
            put(buffer, label_area, 0, &label, style);
        }
        if selected && focused {
            cursor = text.caret(label_area, row);
        }
        if count_width > 0
            && let Some(counts) = viewer.data.counts.get(&item.path)
        {
            buffer.set_stringn(
                area.right() - 2 - count_width,
                area.y + y,
                format!("+{} −{}", counts.added, counts.removed),
                usize::from(count_width - 1),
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

struct TextPaint<'a> {
    target: &'a ModalTarget,
    selected: Option<std::ops::Range<usize>>,
    block: Option<crate::editing::selection::Block>,
    pulse: Option<&'a crate::workspace::YankShape>,
    theme: &'a Theme,
}

impl<'a> TextPaint<'a> {
    fn new(target: &'a ModalTarget, focused: bool, theme: &'a Theme) -> Self {
        let block = focused
            .then(|| target.view.visual_block(&target.document))
            .flatten();
        let selected = target
            .view
            .selection
            .filter(|_| block.is_none() && focused)
            .map(|s| s.range(&target.document, target.view.cursor));
        Self {
            target,
            selected,
            block,
            pulse: focused.then(|| target.yank_shape()).flatten(),
            theme,
        }
    }

    fn caret(&self, area: Rect, row: usize) -> Option<Position> {
        if area.width == 0 || self.target.cursor_line() != row {
            return None;
        }
        let viewport = self.target.view.viewport()?;
        let (x, _) = viewport.caret?;
        Some(Position::new(
            area.x + (x - viewport.gutter).min(area.width - 1),
            area.y,
        ))
    }

    fn line(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        row: usize,
        style: Style,
        emphasis: Option<(std::ops::Range<usize>, Style)>,
    ) -> u16 {
        use crate::editing::columns::cell_width;
        let document = &self.target.document;
        let start = document.line_start(row);
        let line = document.slice(start..document.line_end(row));
        let left = self.target.view.left_column;
        let right = left + usize::from(area.width);
        let matches = self.target.view.search_highlights(document.revision());
        let mut column = 0;
        let mut x = area.x;
        for (byte, grapheme) in line.grapheme_indices(true) {
            let cells = cell_width(grapheme, column);
            let next = column + cells;
            if column >= right {
                break;
            }
            if next > left && cells > 0 {
                let at = start + byte;
                let end = at + grapheme.len();
                let mut color = style;
                if let Some((range, emphasis)) = &emphasis
                    && range.contains(&byte)
                {
                    color = color.patch(*emphasis);
                }
                let hit = matches.get(matches.partition_point(|hit| hit.end <= at));
                let selected = self
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.start < end && at < s.end)
                    || self.block.as_ref().is_some_and(|b| {
                        b.lines.contains(&row)
                            && b.columns.start < next
                            && (b.to_eol || column < b.columns.end)
                    });
                if selected {
                    color = color
                        .bg(self.theme.selection.into())
                        .add_modifier(Modifier::BOLD);
                } else if self
                    .pulse
                    .is_some_and(|shape| shape.covers(row, at, column, cells))
                {
                    color = color.bg(self.theme.picker_selection.into());
                } else if hit.is_some_and(|hit| hit.start < end) {
                    color = color
                        .fg(self.theme.foreground.into())
                        .bg(self.theme.search_match.into());
                }
                let visible = next.min(right) - column.max(left);
                x = area.x + column.saturating_sub(left) as u16;
                if grapheme == "\t" || column < left || next > right {
                    buffer.set_stringn(x, area.y, " ".repeat(visible), visible, color);
                } else {
                    buffer.set_stringn(x, area.y, safe_text(grapheme), visible, color);
                }
                x += visible as u16;
            }
            column = next;
        }
        if line.is_empty()
            && area.width > 0
            && (self
                .selected
                .as_ref()
                .is_some_and(|range| range.contains(&start))
                || self
                    .pulse
                    .is_some_and(|shape| shape.covers_empty_line(row, start)))
        {
            buffer.set_style(area, Style::default().bg(self.theme.selection.into()));
        }
        x
    }
}

struct PatchPaint<'a> {
    coverage: Option<&'a FileCoverage>,
    first: usize,
    split: bool,
    focused: bool,
    theme: &'a Theme,
}

fn paint_patch(
    buffer: &mut Buffer,
    area: Rect,
    hunks: &[std::sync::Arc<DiffHunk>],
    patch: &PatchText,
    PatchPaint {
        coverage,
        first,
        split,
        focused,
        theme,
    }: PatchPaint<'_>,
) -> Option<Position> {
    let mut cursor = None;
    let text = TextPaint::new(&patch.buffer, focused, theme);
    let (left, right) = if split { columns(area) } else { (area, area) };
    let top = patch.buffer.view.top_line;
    let cursor_line = patch.buffer.cursor_line();
    for (row, entry) in patch
        .rows
        .iter()
        .enumerate()
        .skip(top)
        .take(usize::from(area.height))
    {
        let y = area.y + (row - top) as u16;
        let hunk = &hunks[entry.hunk];
        let number = Style::default().fg(theme.picker_muted.into());
        let mut paint_context = |side: Rect, line_number| {
            let gutter = review_gutter(side.width);
            buffer.set_stringn(
                side.x,
                y,
                format!("{line_number:>PATCH_NUMBER_WIDTH$}   "),
                usize::from(gutter),
                number,
            );
            let body = Rect::new(side.x + gutter, y, side.width - gutter, 1);
            text.line(buffer, body, row, Style::default(), None);
            if focused && cursor.is_none() {
                cursor = text.caret(body, row);
            }
        };
        match entry.kind {
            PatchKind::Header => {
                let rect = Rect::new(area.x, y, area.width, 1);
                let style = number.bg(theme.overlay_background.into());
                buffer.set_style(rect, style);
                text.line(buffer, rect, row, style, None);
                if focused {
                    cursor = cursor.or_else(|| text.caret(rect, row));
                }
            }
            PatchKind::Before(i) | PatchKind::After(i) => {
                let line = if matches!(entry.kind, PatchKind::Before(_)) {
                    &hunk.before[i]
                } else {
                    &hunk.after[i]
                };
                paint_context(right, line.new_number);
                if split {
                    paint_context(left, line.old_number);
                }
            }
            PatchKind::Removed(i) | PatchKind::Added(i) => {
                let added = matches!(entry.kind, PatchKind::Added(_));
                let (side, gap, line, pair, sign, accent, bg, inline) = if added {
                    (
                        right,
                        left,
                        &hunk.new[i],
                        hunk.old.get(i),
                        '+',
                        theme.git.added,
                        theme.git.added_background,
                        theme.git.added_inline,
                    )
                } else {
                    (
                        left,
                        right,
                        &hunk.old[i],
                        hunk.new.get(i),
                        '-',
                        theme.git.deleted,
                        theme.git.deleted_background,
                        theme.git.deleted_inline,
                    )
                };
                let emphasis = pair.map(|pair| {
                    let (before, changed, _) = intraline(&line.text, &pair.text);
                    (
                        before.len()..before.len() + changed.len(),
                        Style::default().bg(inline.into()),
                    )
                });
                // Keep the row color under both the numbers and the text.
                let style = Style::default().bg(bg.into());
                let x = paint_changed(
                    buffer, side, y, row, &text, line, sign, style, accent, emphasis,
                );
                let gutter = review_gutter(side.width);
                shade_line_number(
                    buffer,
                    Rect::new(side.x, y, patch_number_width(line.number).min(gutter), 1),
                    coverage.zip(entry.ordinal.map(|ordinal| first + ordinal)),
                    row == cursor_line,
                    theme,
                );
                if line.no_newline && x < side.right() {
                    buffer.set_stringn(
                        x,
                        y,
                        " [no newline]",
                        usize::from(side.right() - x),
                        number,
                    );
                }
                if focused {
                    cursor = cursor.or_else(|| {
                        text.caret(Rect::new(side.x + gutter, y, side.width - gutter, 1), row)
                    });
                }
                if split {
                    buffer.set_stringn(
                        gap.x,
                        y,
                        "╱".repeat(usize::from(gap.width)),
                        usize::from(gap.width),
                        Style::default().fg(theme.pane_separator.into()),
                    );
                }
            }
        }
    }
    cursor
}

#[allow(
    clippy::too_many_arguments,
    reason = "local row painter shares the patch coordinates and styles"
)]
fn paint_changed(
    buffer: &mut Buffer,
    side: Rect,
    y: u16,
    row: usize,
    text: &TextPaint<'_>,
    line: &DiffLine,
    sign: char,
    style: Style,
    accent: crate::theme::ThemeColor,
    emphasis: Option<(std::ops::Range<usize>, Style)>,
) -> u16 {
    let gutter = review_gutter(side.width);
    buffer.set_style(Rect::new(side.x, y, side.width, 1), style);
    buffer.set_stringn(
        side.x,
        y,
        format!("{:>PATCH_NUMBER_WIDTH$} {sign} ", line.number),
        usize::from(gutter),
        style.fg(accent.into()),
    );
    text.line(
        buffer,
        Rect::new(side.x + gutter, y, side.width - gutter, 1),
        row,
        style,
        emphasis,
    )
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

const PATCH_NUMBER_WIDTH: usize = 4;

fn patch_number_width(number: usize) -> u16 {
    (number.max(1).ilog10() as u16 + 1).max(PATCH_NUMBER_WIDTH as u16)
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
    let header = u16::from(area.height > 1);
    let working = Rect::new(
        area.x + offset,
        area.y + header,
        width,
        area.height - header,
    );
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
            old_area.y + header,
            old_area.width,
            old_area.height - header,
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
                    let number = number + 1;
                    let sign = if old_changed { '-' } else { ' ' };
                    let prefix = format!("{number:>PATCH_NUMBER_WIDTH$} {sign} ");
                    let (x, _) = frame.buffer_mut().set_stringn(
                        rect.x,
                        rect.y,
                        prefix,
                        usize::from(rect.width),
                        Style::default().fg(color.into()),
                    );
                    shade_line_number(
                        frame.buffer_mut(),
                        Rect::new(
                            rect.x,
                            rect.y,
                            patch_number_width(number).min(x - rect.x),
                            1,
                        ),
                        colors.coverage.zip(row.removed),
                        false,
                        theme,
                    );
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
    super::paint_document(
        frame.buffer_mut(),
        working,
        document,
        view,
        viewport,
        DocumentStyle { focused, ..colors },
        Some(&rows),
    );
    if !focused {
        return tree_cursor;
    }
    let (column, base) = viewport.caret?;
    let y = rows
        .iter()
        .position(|row| row.working == Some(usize::from(base)))?;
    Some(Position::new(working.x + column, working.y + y as u16))
}
