//! Snacks-style layout and rendering for Den's modal pickers.
use super::{clear_overlay, paint_input, safe_text};
use crate::{
    document::Severity,
    editing::columns::cell_width,
    syntax,
    theme::Theme,
    workspace::{Picker, PickerPreview, PickerRowKind, Workspace, display_width},
};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;

const WIDE: u16 = 120;

fn layout(area: Rect) -> Rect {
    let wide = area.width >= WIDE;
    let eighty = |cells: u16| (u32::from(cells) * 4 / 5) as u16;
    let width = if wide {
        eighty(area.width).max(120)
    } else {
        (area.width / 2).max(80) + 2
    };
    // Snacks measures the full terminal; Den hands us the area above its status line.
    let height = eighty(area.height.saturating_add(1)).max(if wide { 5 } else { 32 });
    let width = width.min(area.width.saturating_sub(2).max(area.width.min(4)));
    let height = height.min(area.height.saturating_sub(2).max(area.height.min(5)));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub(super) fn paint(frame: &mut Frame, area: Rect, picker: &mut Picker, theme: &Theme) -> Rect {
    let mut rect = layout(area);
    let shows_preview = picker.shows_preview();
    if !picker.uses_large_layout() {
        if rect.width > 64 {
            rect.x += (rect.width - 64) / 2;
            rect.width = 64;
        }
        if rect.height > 14 {
            rect.y += (rect.height - 14) / 2;
            rect.height = 14;
        }
    }
    if rect.is_empty() {
        picker.layout_results(0);
        return rect;
    }
    let wide = area.width >= WIDE;
    let bordered = rect.width >= 4 && rect.height >= 5;
    if wide && bordered {
        backdrop(frame.buffer_mut(), area);
    }
    let (main, side) = if wide && bordered && shows_preview {
        let width = rect.width / 2;
        (
            Rect { width, ..rect },
            Some(Rect::new(
                rect.x + width,
                rect.y,
                rect.width - width,
                rect.height,
            )),
        )
    } else {
        (rect, None)
    };
    let inner = if bordered {
        panel(
            frame,
            main,
            &picker.heading(),
            Some(picker.title_badge()),
            theme,
        )
    } else {
        clear_overlay(frame, main, theme);
        main
    };
    let query = Rect { height: 1, ..inner };
    let cursor = paint_query(frame.buffer_mut(), query, picker, theme);
    let mut list = Rect::new(
        inner.x,
        inner.y + 1,
        inner.width,
        inner.height.saturating_sub(1),
    );
    // A compact empty picker can use both rows for recovery feedback. Keep
    // the mark summary if that feedback fits the one row left below it.
    let needs_feedback_row = picker.is_empty()
        && picker.status().is_some_and(|status| {
            picker.marked_count() == 0 || display_width(status, 0) >= usize::from(list.width)
        });
    if bordered && list.height >= 2 && (list.height > 2 || !needs_feedback_row) {
        let header = Rect { height: 1, ..list };
        if picker.is_keymaps() {
            let columns = KeymapColumns::new(header.width, picker.shows_all_keymaps());
            frame.buffer_mut().set_line(
                header.x,
                header.y,
                &Line::from(columns.spans(
                    ["Mode", "Mapping", "Alias for", "Context", "Description"],
                    |_| Style::default().fg(theme.picker_muted.into()),
                    None,
                )),
                header.width,
            );
        } else if picker.reviewing_marks() && list.height == 2 {
            // With room for only one result, keep the escape hatch in the
            // header rather than replacing that result with feedback.
            separator(
                frame.buffer_mut(),
                header,
                "Ctrl-g back · Tab unmark",
                theme,
            );
        } else if picker.marked_count() == 0
            && let Some(key) = picker.insert_path_key()
        {
            let title = if header.width >= 21 {
                "Insert path"
            } else {
                "Path"
            };
            separator_with_badge(frame.buffer_mut(), header, title, Some(key), theme);
        } else if picker.marked_count() == 0 {
            let controls = picker
                .register_controls(header.width)
                .unwrap_or_else(|| picker.source_controls(header.width));
            separator(frame.buffer_mut(), header, &controls, theme);
        } else {
            let summary = picker.mark_summary(usize::from(header.width.saturating_sub(2)));
            separator(frame.buffer_mut(), header, &summary, theme);
        }
        list.y += 1;
        list.height -= 1;
    }
    let preview = if let Some(side) = side {
        Some(panel(frame, side, &picker.preview_heading(), None, theme))
    } else if shows_preview && bordered && rect.height >= 14 {
        let height = (u32::from(rect.height) * 2 / 5) as u16;
        list.height -= height;
        separator(
            frame.buffer_mut(),
            Rect::new(inner.x, list.bottom(), inner.width, 1),
            &picker.preview_heading(),
            theme,
        );
        Some(Rect::new(
            inner.x,
            list.bottom() + 1,
            inner.width,
            height - 1,
        ))
    } else {
        None
    };
    let example = picker.keymap_example();
    let detail = if example.is_some() && list.height >= 3 {
        let height = (if list.width < 42 { 7 } else { 4 }).min(list.height - 1);
        list.height -= height;
        Some(Rect::new(list.x, list.bottom(), list.width, height))
    } else if picker.is_keymaps() && list.width < 105 && list.height >= 6 {
        let rows = if list.width < 35 { 8 } else { 4 };
        let height = rows.min(list.height - 2);
        list.height -= height;
        Some(Rect::new(list.x, list.bottom(), list.width, height))
    } else {
        None
    };
    paint_results(frame.buffer_mut(), list, picker, theme);
    if let Some(detail) = detail
        && let Some(binding) = picker.keymap(picker.selection())
    {
        separator(
            frame.buffer_mut(),
            Rect {
                height: 1,
                ..detail
            },
            "",
            theme,
        );
        let text = example.unwrap_or_else(|| {
            format!(
                " {} {} · {} {}\n {}",
                binding.mode,
                binding.mapping,
                binding.context.label(),
                binding.alias,
                binding.description
            )
        });
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.overlay_foreground.into())),
            Rect::new(detail.x, detail.y + 1, detail.width, detail.height - 1),
        );
    }
    if let Some(preview) = preview {
        paint_preview(frame, preview, picker, theme);
    }
    frame.set_cursor_position(cursor);
    rect
}

pub(super) fn paint_actions(
    frame: &mut Frame,
    area: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Rect> {
    if area.width < 4 || area.height < 5 {
        return None;
    }
    let reserved = ((u32::from(area.height) + 1) * 2 / 5) as u16;
    let reserved = reserved.max(6).min(area.height);
    let review = workspace.refactor_review(usize::from(reserved - 4))?;
    let width = (area.width / 2)
        .clamp(80, 100)
        .saturating_add(2)
        .min(area.width);
    let height = (review.rows.len().max(2) as u16 + 4).min(reserved);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - reserved) / 2,
        width,
        height,
    );
    let inner = panel(frame, rect, "Code actions", None, theme);
    let buffer = frame.buffer_mut();
    let muted = Style::default().fg(theme.picker_muted.into());
    let count = format!("{}/{} ", review.total, review.total);
    if usize::from(inner.width) > count.len() {
        let width = inner.width - count.len() as u16;
        buffer.set_stringn(
            inner.x,
            inner.y,
            format!(" {}", review.footer),
            width.into(),
            muted,
        );
        buffer.set_stringn(inner.x + width, inner.y, &count, count.len(), muted);
    }
    separator(
        buffer,
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
        "",
        theme,
    );
    for (index, (y, row)) in (inner.y + 2..inner.bottom()).zip(review.rows).enumerate() {
        let style = if index == review.selected {
            Style::default()
                .bg(theme.picker_selection.into())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        buffer.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        buffer.set_stringn(
            inner.x,
            y,
            format!(" {}. {}", review.first + index + 1, safe_text(&row.label)),
            inner.width.into(),
            style,
        );
    }
    Some(rect)
}

fn panel(frame: &mut Frame, rect: Rect, title: &str, badge: Option<&str>, theme: &Theme) -> Rect {
    clear_overlay(frame, rect, theme);
    let border = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.overlay_border.into()));
    let inner = border.inner(rect);
    frame.render_widget(border, rect);
    title_at(
        frame.buffer_mut(),
        Rect::new(inner.x, rect.y, inner.width, 1),
        title,
        badge,
        theme,
    );
    inner
}

pub(super) fn title_at(
    buffer: &mut Buffer,
    row: Rect,
    title: &str,
    badge: Option<&str>,
    theme: &Theme,
) {
    if title.is_empty() || row.width < 3 {
        return;
    }
    let badge = badge.map(|label| format!(" {label} "));
    let badge_width = badge.as_deref().map_or(0, |label| display_width(label, 0)) as u16;
    let (badge, badge_width) = if row.width > badge_width + 7 {
        (badge, badge_width)
    } else {
        (None, 0)
    };
    let title = format!(
        " {} ",
        clipped(&safe_text(title), usize::from(row.width - badge_width - 2))
    );
    let width = display_width(&title, 0) as u16;
    let x = row.x + (row.width - width - badge_width) / 2;
    buffer.set_stringn(
        x,
        row.y,
        title,
        width.into(),
        Style::default().fg(theme.picker_title.into()),
    );
    if let Some(badge) = badge {
        buffer.set_stringn(
            x + width,
            row.y,
            badge,
            badge_width.into(),
            Style::default()
                .fg(theme.syntax.operator.into())
                .bg(theme.picker_preview_line.into())
                .add_modifier(Modifier::ITALIC),
        );
    }
}

fn separator(buffer: &mut Buffer, row: Rect, title: &str, theme: &Theme) {
    separator_with_badge(buffer, row, title, None, theme);
}

fn separator_with_badge(
    buffer: &mut Buffer,
    row: Rect,
    title: &str,
    badge: Option<&str>,
    theme: &Theme,
) {
    buffer.set_stringn(
        row.x,
        row.y,
        "─".repeat(row.width.into()),
        row.width.into(),
        Style::default().fg(theme.overlay_border.into()),
    );
    title_at(buffer, row, title, badge, theme);
}

fn backdrop(buffer: &mut Buffer, area: Rect) {
    let dim = |color| match color {
        Color::Rgb(r, g, b) => {
            let f = |value| (u16::from(value) * 3 / 5) as u8;
            Color::Rgb(f(r), f(g), f(b))
        }
        _ => color,
    };
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut buffer[(x, y)];
            cell.fg = dim(cell.fg);
            cell.bg = dim(cell.bg);
        }
    }
}

fn paint_query(buffer: &mut Buffer, row: Rect, picker: &Picker, theme: &Theme) -> Position {
    let mut query = picker.query_view();
    let accent = Style::default().fg(theme.picker_accent.into());
    let muted = Style::default().fg(theme.picker_muted.into());
    let total = format!("{}/{}", picker.len(), picker.candidate_count());
    let count = if picker.marked_count() == 0 {
        total
    } else {
        let marks = format!(
            "{} marked · {} hidden",
            picker.marked_count(),
            picker.hidden_marks()
        );
        if display_width(&marks, 0) + total.len() + 12 <= usize::from(row.width) {
            format!("{marks} · {total}")
        } else {
            marks
        }
    };
    let count_width = display_width(&count, 0) as u16 + 1;
    let mut editor = row;
    if row.width >= count_width + 8 {
        editor.width -= count_width;
        buffer.set_stringn(
            editor.right(),
            row.y,
            format!("{count} "),
            usize::from(count_width),
            muted,
        );
    }
    if let Some(pattern) = picker.static_pattern().filter(|_| editor.width >= 23) {
        let pattern = clipped(&safe_text(&pattern), usize::from(editor.width / 3));
        let width = display_width(&pattern, 0) as u16 + 1;
        buffer.set_stringn(editor.x, row.y, pattern, width.into(), muted);
        editor.x += width;
        editor.width -= width;
    }
    if query.prefix == '>' && editor.width >= 3 {
        buffer.set_stringn(editor.x, row.y, "", 1, accent);
        editor.x += 2;
        editor.width -= 2;
        query.prefix = '\0';
    }
    paint_input(buffer, editor, query, theme)
}

pub(super) fn icon(name: &str, theme: &Theme) -> (&'static str, Style) {
    let basename = name.rsplit('/').next().unwrap_or(name);
    let file = basename
        .rsplit_once(':')
        .filter(|(_, line)| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()))
        .map_or(basename, |(file, _)| file);
    let palette = &theme.picker_icons;
    let (glyph, color) = match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("rs") => ("", palette.rust),
        Some("py" | "pyi") => ("", palette.python),
        Some("toml") => ("", palette.toml),
        Some("lua") => ("", palette.lua),
        Some("md") => ("", palette.markdown),
        Some("markdown") => ("", palette.markdown),
        Some("js") => ("", palette.javascript),
        Some("jsx") => ("", palette.jsx),
        Some("ts") => ("", palette.typescript),
        Some("tsx") => ("", palette.tsx),
        Some("json" | "jsonc") => ("", palette.json),
        Some("yaml" | "yml") => ("", palette.yaml),
        Some("sh") => ("", palette.shell),
        Some("bash") => ("", palette.bash),
        Some("lock") => ("", palette.lock),
        Some("txt") => ("󰈙", palette.text),
        _ => ("󰈔", theme.overlay_foreground),
    };
    (glyph, Style::default().fg(color.into()))
}

fn path_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    name: &str,
    budget: usize,
    theme: &Theme,
    matches: &mut Matches,
) {
    let (dir, file) = name.split_at(name.rfind('/').map_or(0, |at| at + 1));
    let name = if display_width(name, 0) > budget.max(22) && dir.contains('/') {
        let first = dir.trim_start_matches('/').split('/').next().unwrap_or("");
        format!("{first}/…/{file}")
    } else {
        name.to_owned()
    };
    let name = safe_text(&name);
    let split = name.rfind('/').map_or(0, |at| at + 1);
    matches.push(spans, &name, |index| {
        if index < split {
            Style::default().fg(theme.picker_muted.into())
        } else {
            Style::default()
        }
    });
}

struct KeymapColumns([usize; 4]);

impl KeymapColumns {
    fn new(width: u16, all: bool) -> Self {
        let width = usize::from(width);
        let mode = 6.min(width);
        let mapping = (width / 4).clamp(9, 20);
        let alias = (width / 5).clamp(9, 20);
        let context = if all { (width / 5).clamp(9, 18) } else { 0 };
        Self([mode, mapping, alias, context])
    }

    fn spans(
        &self,
        fields: [&str; 5],
        style: impl Fn(usize) -> Style,
        mut matches: Option<&mut Matches>,
    ) -> Vec<Span<'static>> {
        let mut spans = vec![Span::raw(" ")];
        for (index, width) in self.0.into_iter().enumerate() {
            if width != 0 {
                let value = clipped(fields[index], width.saturating_sub(2));
                let space = width.saturating_sub(display_width(&value, 0));
                if let Some(matches) = matches.as_deref_mut() {
                    matches.push(&mut spans, &value, |_| style(index));
                } else {
                    spans.push(Span::styled(value, style(index)));
                }
                spans.push(Span::raw(" ".repeat(space)));
            }
        }
        if let Some(matches) = matches {
            matches.push(&mut spans, fields[4], |_| style(4));
        } else {
            spans.push(Span::styled(fields[4].to_owned(), style(4)));
        }
        spans
    }
}

fn paint_results(buffer: &mut Buffer, mut area: Rect, picker: &mut Picker, theme: &Theme) {
    let feedback = if area.height >= 2 && !picker.is_empty() && picker.status().is_some() {
        area.height -= 1;
        Some(area.bottom())
    } else {
        None
    };
    let viewport = picker.layout_results(if area.width == 0 {
        0
    } else {
        usize::from(area.height)
    });
    let muted = Style::default().fg(theme.picker_muted.into());
    let has_marks = picker.marked_count() != 0;
    let keymap_columns = KeymapColumns::new(area.width, picker.shows_all_keymaps());
    let mut matches = Matches::new(picker, theme);
    for (y, row) in (area.y..area.bottom()).zip(viewport) {
        let Some(label) = picker.display_label(row) else {
            break;
        };
        let Some(kind) = picker.row_kind(row) else {
            break;
        };
        let label = label.as_ref();
        let mut spans = vec![if picker.result_marked(row) {
            Span::styled("✓ ", Style::default().fg(theme.picker_accent.into()))
        } else if has_marks {
            Span::raw("  ")
        } else {
            Span::raw(" ")
        }];
        let detail = picker.match_line(row).unwrap_or_default();
        let path_budget = if detail.is_empty() {
            area.width.saturating_sub(5)
        } else {
            area.width / 2
        };
        match kind {
            PickerRowKind::Keymap => {
                let Some(binding) = picker.keymap(row) else {
                    continue;
                };
                spans = keymap_columns.spans(
                    [
                        binding.mode,
                        binding.mapping,
                        binding.alias,
                        binding.context.label(),
                        binding.description,
                    ],
                    |index| match index {
                        0 => Style::default().fg(theme.syntax.operator.into()),
                        1 | 4 => Style::default(),
                        _ => muted,
                    },
                    Some(&mut matches),
                );
            }
            PickerRowKind::Diagnostic(severity, source) => {
                let (glyph, color) = match severity {
                    Severity::Error => ("", theme.virtual_text.error_foreground),
                    Severity::Warning => ("", theme.virtual_text.warn_foreground),
                    Severity::Information => ("", theme.virtual_text.info_foreground),
                    Severity::Hint => ("", theme.virtual_text.hint_foreground),
                };
                spans.push(Span::styled(
                    format!("{glyph}  "),
                    Style::default().fg(color.into()),
                ));
                matches.push(
                    &mut spans,
                    &safe_text(detail.split_once(": ").map_or(detail, |(_, msg)| msg)),
                    |_| Style::default(),
                );
                if let Some(source) = source {
                    spans.push(Span::styled(format!("  {}", safe_text(source)), muted));
                }
                let (glyph, style) = icon(label, theme);
                spans.push(Span::styled(format!(" {glyph} "), style));
                path_spans(&mut spans, label, path_budget.into(), theme, &mut matches);
            }
            PickerRowKind::Nest(current) => {
                spans.push(Span::styled(
                    if current { "* " } else { "  " },
                    Style::default().fg(theme.picker_accent.into()),
                ));
                matches.push(&mut spans, &safe_text(label), |_| Style::default());
                if !detail.is_empty() {
                    spans.push(Span::raw("  "));
                    matches.push(&mut spans, &safe_text(detail), |_| muted);
                }
            }
            PickerRowKind::CurrentChoice(current) => {
                spans.push(Span::styled(if current { "* " } else { "  " }, muted));
                matches.push(&mut spans, &safe_text(label), |_| Style::default());
            }
            PickerRowKind::PiCommand(kind, description) => {
                let (kind, color) = super::completion::pi_command_kind(kind, theme);
                let width = usize::from(area.width.saturating_sub(1));
                let kind_width = display_width(kind, 0) + 2;
                let show_kind = width >= kind_width + 8;
                let label = clipped(
                    label,
                    width.saturating_sub(if show_kind { kind_width } else { 0 }),
                );
                matches.push(&mut spans, &label, |_| Style::default());
                if show_kind {
                    spans.push(Span::styled(
                        format!("  {kind}"),
                        Style::default().fg(color.into()),
                    ));
                }
                if !description.is_empty() {
                    spans.push(Span::raw("  "));
                    matches.push(&mut spans, &safe_text(description), |_| muted);
                }
            }
            PickerRowKind::PiThinking(current) => {
                let selected_level = Style::default().fg(theme.syntax.enum_member.into());
                spans.push(Span::styled(
                    if current { "* " } else { "  " },
                    selected_level,
                ));
                matches.push(&mut spans, &safe_text(label), |_| Style::default());
            }
            PickerRowKind::PiExchange { reply } => {
                let (role, color) = if reply {
                    ("Pi   ", theme.syntax.function)
                } else {
                    ("You  ", theme.syntax.r#type)
                };
                spans.push(Span::styled(role, Style::default().fg(color.into())));
                matches.push(&mut spans, &safe_text(label), |_| Style::default());
            }
            PickerRowKind::PiSession {
                title,
                directory,
                named,
                attached,
                outside_scope,
                last_message_age,
            } => {
                let mismatch = Style::default().fg(theme.syntax.literal.into());
                if attached {
                    spans.push(Span::styled(
                        "* ",
                        Style::default().fg(theme.syntax.enum_member.into()),
                    ));
                }
                if outside_scope {
                    spans.push(Span::styled("! ", mismatch));
                }
                let prefix: usize = spans.iter().map(Span::width).sum();
                let available = usize::from(area.width).saturating_sub(prefix);
                let min_body = if outside_scope { 20 } else { 10 };
                let age = last_message_age.filter(|age| age.len() + min_body <= available);
                let body = available.saturating_sub(age.map_or(0, |age| age.len() + 2));
                let title = safe_text(title);
                let directory = safe_text(directory);
                let separator = "  ·  ";
                let divider_width = display_width(separator, 0);
                // Prefer the title on narrow rows, but keep a recognizable path
                // suffix next to mismatched sessions when there is room.
                let path_room = body.saturating_sub(display_width(&title, 0) + divider_width);
                let directory_width = display_width(&directory, 0);
                let path_budget = if outside_scope && body >= 18 {
                    path_room.max(body / 3)
                } else {
                    path_room
                }
                .min(directory_width);
                let show_path =
                    path_budget > 0 && (path_budget >= 3 || path_budget == directory_width);
                let mut label = if show_path {
                    clipped(&title, body - divider_width - path_budget)
                } else {
                    clipped(&title, body)
                };
                let title_end = label.len();
                if show_path {
                    label.push_str(separator);
                    label.push_str(&grep_path(&directory, path_budget));
                }
                let title_style = if named {
                    Style::default().fg(theme.virtual_text.warn_foreground.into())
                } else {
                    Style::default()
                };
                matches.push(&mut spans, &label, |at| {
                    if at < title_end {
                        title_style
                    } else if at >= title_end + separator.len() && outside_scope {
                        mismatch
                    } else {
                        muted
                    }
                });
                if let Some(age) = age {
                    let padding = available.saturating_sub(display_width(&label, 0) + age.len());
                    spans.push(Span::styled(format!("{}{age}", " ".repeat(padding)), muted));
                }
            }
            PickerRowKind::Register(letter) => {
                let color = match letter {
                    'a'..='z' => theme.syntax.literal,
                    '0'..='9' => theme.syntax.operator,
                    '-' => theme.git.deleted,
                    _ => theme.picker_accent,
                };
                spans.push(Span::styled("[", muted));
                spans.push(Span::styled(
                    letter.to_string(),
                    Style::default().fg(color.into()),
                ));
                spans.push(Span::styled("] ", muted));
                let excerpt = label.split_once(' ').map_or(label, |(_, excerpt)| excerpt);
                let excerpt = clipped(excerpt, usize::from(area.width.saturating_sub(5)));
                matches.push(&mut spans, &excerpt, |_| Style::default());
            }
            PickerRowKind::Project => {
                spans.push(Span::styled(
                    "󰉋  ",
                    Style::default().fg(theme.overlay_border.into()),
                ));
                path_spans(&mut spans, label, path_budget.into(), theme, &mut matches);
            }
            PickerRowKind::Bookmark(slot) => {
                spans.push(Span::styled(format!("{slot}  "), muted));
                path_spans(
                    &mut spans,
                    label.split_once("  ").map_or(label, |(_, path)| path),
                    path_budget.into(),
                    theme,
                    &mut matches,
                );
            }
            PickerRowKind::Symbol { kind, depth } => {
                let (name, _) = label.rsplit_once(':').unwrap_or((label, ""));
                let continued = matches!(picker.row_kind(row + 1), Some(PickerRowKind::Symbol { depth: next, .. }) if next == depth);
                spans.push(Span::styled(
                    format!(
                        "{}{}╴",
                        "  ".repeat(depth.min(8)),
                        if continued { '├' } else { '└' }
                    ),
                    muted,
                ));
                let (glyph, color) = match kind {
                    2..=4 => ("", theme.syntax.r#type),
                    5 | 10 | 11 | 23 => ("󰠱", theme.syntax.r#type),
                    7 | 8 | 13 | 14 | 22 => ("󰀫", theme.syntax.property),
                    _ => ("󰊕", theme.syntax.function),
                };
                spans.push(Span::styled(
                    format!("{glyph}  "),
                    Style::default().fg(color.into()),
                ));
                matches.push(&mut spans, &safe_text(name), |_| Style::default());
            }
            other => {
                match other {
                    PickerRowKind::Buffer {
                        id,
                        status,
                        dirty,
                        tabs,
                    } => {
                        let modified = if dirty { '+' } else { ' ' };
                        spans.push(Span::styled(format!("{id:<3}{modified}{status} "), muted));
                        if !tabs.is_empty() {
                            let membership = tabs
                                .iter()
                                .map(|(number, visible)| {
                                    format!("{number}{}", if *visible { "*" } else { "" })
                                })
                                .collect::<Vec<_>>()
                                .join(",");
                            let width = usize::from(area.width / 3).min(32);
                            let membership = clipped(&membership, width);
                            spans.push(Span::styled(format!("[{membership}] "), muted));
                        }
                    }
                    PickerRowKind::Changed(status) => {
                        let color = if status.contains('D') {
                            theme.git.deleted
                        } else if status.contains('A') || status == "??" {
                            theme.git.added
                        } else {
                            theme.git.changed
                        };
                        spans.push(Span::styled(
                            format!("{status} "),
                            Style::default().fg(color.into()),
                        ));
                    }
                    _ => {}
                }
                let grep = picker.grep_location(row);
                let (glyph, style) = icon(grep.map_or(label, |(path, _, _)| path), theme);
                spans.push(Span::styled(format!("{glyph} "), style));
                if let Some((path, line, column)) = grep {
                    let coordinates = format!(":{line}:{column}");
                    let room = usize::from(area.width).saturating_sub(6 + coordinates.len());
                    let path = grep_path(
                        path,
                        room.min(
                            usize::from(path_budget)
                                .saturating_sub(coordinates.len())
                                .max(5),
                        ),
                    );
                    path_spans(
                        &mut spans,
                        &format!("{path}{coordinates}"),
                        area.width.into(),
                        theme,
                        &mut matches,
                    );
                } else if matches!(other, PickerRowKind::Buffer { .. }) {
                    let prefix: usize = spans
                        .iter()
                        .map(|span| display_width(&span.content, 0))
                        .sum();
                    let label = super::buffer_row::identity_suffix(
                        &safe_text(label),
                        usize::from(area.width).saturating_sub(prefix),
                    );
                    path_spans(
                        &mut spans,
                        &label,
                        usize::from(area.width).saturating_sub(prefix),
                        theme,
                        &mut matches,
                    );
                } else {
                    path_spans(&mut spans, label, path_budget.into(), theme, &mut matches);
                }
                if !detail.is_empty() && !matches!(other, PickerRowKind::Changed(_)) {
                    spans.push(Span::raw(" "));
                    let source = detail;
                    let (display, start) = grep.map_or_else(
                        || (clipped(source, 300), 0),
                        |(_, _, column)| {
                            grep_excerpt_at(source, column - 1, usize::from(area.width / 2).max(8))
                        },
                    );
                    let display = safe_text(&display);
                    let hits = picker.literal_hits(&display);
                    let colors = picker.row_colors(row);
                    let prefix = if start == 0 { 0 } else { '…'.len_utf8() };
                    matches.push(&mut spans, &display, |byte| {
                        let style = Style::default();
                        if hits.iter().any(|hit| hit.contains(&byte)) {
                            return style.fg(theme.picker_accent.into());
                        }
                        byte.checked_sub(prefix)
                            .map(|column| start + column)
                            .filter(|&offset| {
                                source.as_bytes().get(offset) == display.as_bytes().get(byte)
                            })
                            .and_then(|offset| crate::syntax::role_at(colors, offset))
                            .and_then(|role| theme.syntax.color(role))
                            .map_or(style, |color| style.fg(color.into()))
                    });
                }
            }
        }
        buffer.set_line(area.x, y, &Line::from(spans), area.width);
        if row == picker.selection() {
            buffer.set_style(
                Rect::new(area.x, y, area.width, 1),
                Style::default()
                    .bg(theme.picker_selection.into())
                    .add_modifier(Modifier::BOLD),
            );
        }
    }
    if !area.is_empty() && picker.is_empty() {
        let status = picker.status().unwrap_or("No matches");
        use ratatui::widgets::Widget;
        Paragraph::new(format!(" {}", safe_text(status)))
            .style(muted)
            .wrap(Wrap { trim: false })
            .render(area, buffer);
    } else if let Some(row) = feedback
        && let Some(status) = picker.status()
    {
        buffer.set_stringn(area.x, row, safe_text(status), area.width.into(), muted);
    }
}

struct Matches {
    exact: Option<String>,
    fuzzy: Option<(Pattern, Matcher, Vec<char>, Vec<u32>)>,
    color: Color,
}

impl Matches {
    fn new(picker: &Picker, theme: &Theme) -> Self {
        let query = picker.query();
        let fuzzy = (picker.filter_mode() == "Fuzzy" && !query.is_empty() && query.len() <= 128)
            .then(|| {
                (
                    Pattern::parse(query, CaseMatching::Smart, Normalization::Smart),
                    Matcher::new(Config::DEFAULT.match_paths()),
                    Vec::new(),
                    Vec::new(),
                )
            });
        Self {
            exact: picker.exact_highlight_pattern(),
            fuzzy,
            color: theme.picker_accent.into(),
        }
    }

    fn push(&mut self, spans: &mut Vec<Span<'_>>, text: &str, style_at: impl Fn(usize) -> Style) {
        let text = clipped(text, 300);
        let mut matched: &[u32] = &[];
        if let Some((pattern, matcher, scratch, indices)) = &mut self.fuzzy {
            indices.clear();
            if pattern
                .indices(Utf32Str::new(&text, scratch), matcher, indices)
                .is_some()
            {
                indices.sort_unstable();
                matched = indices;
            }
        }
        let exact = self
            .exact
            .as_deref()
            .map_or_else(Vec::new, |pattern| Picker::exact_highlights(pattern, &text));
        let mut start = 0;
        let mut style = style_at(0);
        let mut exact = exact.into_iter().peekable();
        for (index, (byte, grapheme)) in text.grapheme_indices(true).enumerate() {
            while exact.peek().is_some_and(|span| span.end <= byte) {
                exact.next();
            }
            let mut next = style_at(byte);
            if matched.binary_search(&(index as u32)).is_ok()
                || exact
                    .peek()
                    .is_some_and(|span| span.start < byte + grapheme.len())
            {
                next = next.fg(self.color);
            }
            if next != style {
                if byte > start {
                    spans.push(Span::styled(text[start..byte].to_owned(), style));
                }
                start = byte;
                style = next;
            }
        }
        if start < text.len() {
            spans.push(Span::styled(text[start..].to_owned(), style));
        }
    }
}

fn paint_preview(frame: &mut Frame, area: Rect, picker: &Picker, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    let muted = Style::default().fg(theme.picker_muted.into());
    let current = Style::default().bg(theme.picker_preview_line.into());
    let buffer = frame.buffer_mut();
    let mut next = area.y;
    match picker.prepared_preview() {
        Some(PickerPreview::Text {
            text,
            syntax: colors,
            line,
        }) => {
            let count = text.line_len().max(1);
            let gutter = (count.ilog10() as usize + 1).max(2) + usize::from(!colors.is_empty());
            let first = line
                .unwrap_or(0)
                .saturating_sub(usize::from(area.height) / 2)
                .min(count.saturating_sub(usize::from(area.height)));
            for (y, number) in (area.y..area.bottom()).zip(first..count) {
                let (text, offset) = if text.line_len() == 0 {
                    (String::new(), 0)
                } else {
                    (text.line(number).to_string(), text.byte_of_line(number))
                };
                let width = usize::from(area.width.saturating_sub(gutter as u16 + 4));
                let grep = picker
                    .grep_location(picker.selection())
                    .filter(|(_, target, _)| *target == number + 1);
                let styled = if let Some((_, _, column)) =
                    grep.filter(|(_, _, column)| *column > width / 2)
                {
                    let excerpt =
                        grep_excerpt(text.trim_end_matches(['\n', '\r']), column - 1, width);
                    preview_text(&excerpt, 0, &[], width, theme, picker)
                } else {
                    preview_text(&text, offset, colors, width, theme, picker)
                };
                let spans =
                    std::iter::once(Span::styled(format!(" {:>gutter$}   ", number + 1), muted))
                        .chain(styled)
                        .collect::<Vec<_>>();
                buffer.set_line(area.x, y, &Line::from(spans), area.width);
                if *line == Some(number) {
                    buffer.set_style(Rect::new(area.x, y, area.width, 1), current);
                }
                next = y + 1;
            }
        }
        Some(PickerPreview::Directory(entries)) => {
            for (y, (name, directory)) in (area.y..area.bottom()).zip(entries) {
                let (glyph, style) = if *directory {
                    ("󰉋", Style::default().fg(theme.overlay_border.into()))
                } else {
                    icon(name, theme)
                };
                buffer.set_line(
                    area.x,
                    y,
                    &Line::from(vec![
                        Span::styled(format!(" {glyph}  "), style),
                        Span::raw(safe_text(name)),
                    ]),
                    area.width,
                );
            }
            return;
        }
        Some(PickerPreview::Diff(text)) => {
            next = paint_diff(
                buffer,
                area,
                text,
                picker.label(picker.selection()).unwrap_or_default(),
                theme,
            );
        }
        Some(PickerPreview::Message(message)) => {
            buffer.set_stringn(
                area.x,
                area.y,
                format!(" {message}"),
                area.width.into(),
                muted,
            );
            return;
        }
        None => {
            for (y, (number, text, matched)) in
                (area.y..area.bottom()).zip(picker.fallback_preview(area.height.into()))
            {
                let line = Line::from(vec![
                    Span::styled(format!(" {number:>2}   "), muted),
                    Span::raw(safe_text(
                        &if let Some((_, _, column)) = picker
                            .grep_location(picker.selection())
                            .filter(|(_, target, _)| *target == number)
                        {
                            grep_excerpt(
                                text,
                                column - 1,
                                usize::from(area.width).saturating_sub(6),
                            )
                        } else {
                            clipped(text, usize::from(area.width).saturating_sub(6))
                        }
                        .replace('\t', "  "),
                    )),
                ]);
                buffer.set_line(area.x, y, &line, area.width);
                if matched {
                    buffer.set_style(Rect::new(area.x, y, area.width, 1), current);
                }
                next = y + 1;
            }
            if next == area.y {
                return;
            }
        }
    }
    for y in next..area.bottom() {
        buffer.set_stringn(area.x, y, "~", 1, muted);
    }
}

fn preview_text(
    text: &str,
    offset: usize,
    colors: &[syntax::Span],
    width: usize,
    theme: &Theme,
    picker: &Picker,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut column = 0;
    let hits = picker.literal_hits(text);
    for (byte, grapheme) in text.grapheme_indices(true) {
        let symbol = if grapheme == "\t" {
            " ".repeat(cell_width(grapheme, column))
        } else {
            safe_text(grapheme)
        };
        let cells = display_width(&symbol, column);
        if column + cells > width {
            break;
        }
        if column % 4 == 0
            && grapheme == " "
            && text[..byte].trim().is_empty()
            && text[byte..].starts_with("    ")
        {
            spans.push(Span::styled(
                "▎",
                Style::default().fg(theme.indent_guide.into()),
            ));
        } else {
            let role = syntax::role_at(colors, offset + byte);
            let style = if hits.iter().any(|hit| hit.contains(&byte)) {
                Style::default().fg(theme.picker_accent.into())
            } else if role == Some(syntax::Role::Todo) {
                Style::default()
                    .fg(theme.syntax.literal.into())
                    .add_modifier(Modifier::BOLD)
            } else {
                role.and_then(|role| theme.syntax.color(role))
                    .map_or(Style::default(), |color| Style::default().fg(color.into()))
            };
            spans.push(Span::styled(symbol, style));
        }
        column += cells;
    }
    spans
}

fn paint_diff(buffer: &mut Buffer, area: Rect, text: &str, name: &str, theme: &Theme) -> u16 {
    let title = Line::styled(
        format!("  󰈔   {}", safe_text(name)),
        Style::default().fg(theme.overlay_border.into()),
    );
    buffer.set_line(
        area.x,
        area.y + u16::from(area.height >= 3),
        &title,
        area.width,
    );
    let start = (area.y + 3).min(area.bottom());
    let mut next = start;
    let mut numbers = [0, 0];
    for line in text.lines() {
        if next == area.bottom() {
            break;
        }
        if let Some(hunk) = line.strip_prefix("@@ -") {
            for (i, field) in hunk.split_ascii_whitespace().take(2).enumerate() {
                numbers[i] = field
                    .trim_start_matches('+')
                    .split(',')
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
            buffer.set_stringn(
                area.x,
                next,
                "───────┐",
                area.width.into(),
                Style::default().fg(theme.picker_muted.into()),
            );
        } else if let [kind @ (b' ' | b'+' | b'-'), ..] = line.as_bytes()
            && numbers != [0, 0]
        {
            let before = if *kind != b'+' {
                let n = numbers[0];
                numbers[0] += 1;
                format!("{n:>3}")
            } else {
                "   ".into()
            };
            let after = if *kind != b'-' {
                let n = numbers[1];
                numbers[1] += 1;
                format!("{n:>3}")
            } else {
                "   ".into()
            };
            let style = match kind {
                b'+' => Style::default()
                    .bg(theme.git.added_background.into())
                    .fg(theme.git.added.into()),
                b'-' => Style::default()
                    .bg(theme.git.deleted_background.into())
                    .fg(theme.git.deleted.into()),
                _ => Style::default(),
            };
            buffer.set_style(Rect::new(area.x, next, area.width, 1), style);
            buffer.set_stringn(
                area.x,
                next,
                format!("{before} {after}  {}", safe_text(line)),
                area.width.into(),
                style,
            );
        } else {
            continue;
        }
        next += 1;
    }
    if next == start && start < area.bottom() {
        let muted = Style::default().fg(theme.picker_muted.into());
        buffer.set_stringn(area.x, start, " No text diff", area.width.into(), muted);
        next += 1;
    }
    next
}

fn grep_path(path: &str, width: usize) -> String {
    if display_width(path, 0) <= width {
        return path.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut cells = 1; // Leading ellipsis.
    let mut suffix = None;
    for (byte, grapheme) in path.grapheme_indices(true).rev() {
        // The slash isn't part of the candidate suffix.
        if grapheme == "/" {
            suffix = Some(&path[byte + 1..]);
        }
        cells += cell_width(grapheme, 0);
        if cells > width {
            break;
        }
    }
    match suffix {
        Some(suffix) => format!("…{suffix}"),
        None => format!(
            "…{}",
            clipped(path.rsplit('/').next().unwrap_or(path), width - 1)
        ),
    }
}

fn grep_excerpt(text: &str, hit: usize, width: usize) -> String {
    grep_excerpt_at(text, hit, width).0
}

fn grep_excerpt_at(text: &str, mut hit: usize, width: usize) -> (String, usize) {
    hit = hit.min(text.len());
    while !text.is_char_boundary(hit) {
        hit -= 1;
    }
    if hit < width / 2 || width < 2 {
        return (clipped(text, width), 0);
    }
    let start = text[..hit]
        .grapheme_indices(true)
        .rev()
        .nth(width / 8)
        .map_or(0, |(byte, _)| byte);
    if start == 0 {
        return (clipped(text, width), 0);
    }
    (format!("…{}", clipped(&text[start..], width - 1)), start)
}

fn clipped(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut column = 0;
    let mut end = 0;
    let mut previous = 0;
    for (byte, grapheme) in text.grapheme_indices(true) {
        let cells = cell_width(grapheme, column);
        if column + cells > width {
            return format!("{}…", &text[..if column < width { end } else { previous }]);
        }
        column += cells;
        previous = end;
        end = byte + grapheme.len();
    }
    text.to_owned()
}
