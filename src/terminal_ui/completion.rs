//! Blink-style caret-anchored candidate menu. Selection never moves the caret.
use super::{
    Block, Frame, Line, Modifier, Position, Rect, Span, Style, Theme, ThemeColor, display_width,
};
use crate::workspace::{
    PiCommandKind,
    completion::{CompletionView, Kind},
};

#[cfg(test)]
mod pi_commands_tests;
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;

const MAX_ROWS: usize = 8;
const MIN_MENU_HEIGHT: u16 = 3;

fn kind(kind: Kind, theme: &Theme) -> (&'static str, ThemeColor) {
    let syntax = &theme.syntax;
    match kind {
        Kind::Word => ("󰉿Word", theme.completion_kind),
        Kind::Text => ("󰉿Text", theme.completion_kind),
        Kind::Method => ("󰊕Method", syntax.function),
        Kind::Function => ("󰊕Function", syntax.function),
        Kind::Constructor => ("󰒓Constructor", syntax.function),
        Kind::Field => ("󰜢Field", syntax.property),
        Kind::Variable => ("󰆦Variable", syntax.parameter),
        Kind::Class => ("󱡠Class", syntax.r#type),
        Kind::Interface => ("󱡠Interface", syntax.r#type),
        Kind::Module => ("󰅩Module", syntax.r#type),
        Kind::Property => ("󰖷Property", syntax.property),
        Kind::Value => ("󰦨Value", syntax.literal),
        Kind::Enum => ("󰦨Enum", syntax.r#type),
        Kind::Keyword => ("󰻾Keyword", syntax.keyword),
        Kind::File => ("󰈔File", theme.completion_kind),
        Kind::Folder => ("󰉋Folder", syntax.function),
        Kind::EnumMember => ("󰦨EnumMember", syntax.enum_member),
        Kind::Constant => ("󰏿Constant", syntax.literal),
        Kind::Struct => ("󱡠Struct", syntax.function),
        Kind::Operator => ("󰪚Operator", syntax.operator),
        Kind::TypeParameter => ("󰬛TypeParameter", syntax.parameter),
        Kind::Pi(kind) => pi_command_kind(kind, theme),
    }
}

pub(super) fn pi_command_kind(kind: PiCommandKind, theme: &Theme) -> (&'static str, ThemeColor) {
    match kind {
        PiCommandKind::Action => ("󰘳Action", theme.syntax.keyword),
        PiCommandKind::Skill => ("󰉿Skill", theme.syntax.enum_member),
        PiCommandKind::Template => ("󰈔Template", theme.syntax.r#type),
        PiCommandKind::Extension => ("󰅩Extension", theme.syntax.literal),
    }
}

/// Return the whole-grapheme prefix and its width, including any ellipsis.
fn fit(text: &str, budget: usize) -> (&str, usize, bool) {
    let width = display_width(text, 0);
    if width <= budget {
        return (text, width, false);
    }
    if budget == 0 {
        return ("", 0, false);
    }
    let mut cells = 0;
    for (at, grapheme) in text.grapheme_indices(true) {
        let advance = display_width(grapheme, cells);
        if cells + advance >= budget {
            return (&text[..at], cells + 1, true);
        }
        cells += advance;
    }
    unreachable!("width exceeds the budget")
}

pub(super) fn paint(
    frame: &mut Frame,
    mut pane: Rect,
    editor: Rect,
    caret: Position,
    view: CompletionView<'_>,
    theme: &Theme,
) -> Option<(Rect, Option<usize>)> {
    if pane.width < 8 {
        return None;
    }
    let adjacent_rows = |area: Rect| {
        (
            caret.y.saturating_sub(area.y),
            area.bottom().saturating_sub(caret.y + 1),
        )
    };
    let (mut above, mut below) = adjacent_rows(pane);
    if above.max(below) < MIN_MENU_HEIGHT {
        // If even one bordered candidate row won't fit, borrow vertical editor space.
        pane.y = editor.y;
        pane.height = editor.height;
        (above, below) = adjacent_rows(pane);
    }
    let desired = view.items.len().min(MAX_ROWS) as u16 + 2;
    let under = below >= desired || below >= above;
    let height = desired.min(if under { below } else { above });
    if height < MIN_MENU_HEIGHT {
        return None;
    }
    let rows = usize::from(height - 2);
    let mut label_max = 0;
    let mut detail_max = 0;
    let mut kind_max = 0;
    let mut import_max = 0;
    let compact_pi = pane.width < 23
        && view
            .items
            .iter()
            .any(|item| matches!(item.kind, Kind::Pi(_)));
    let kind_badge = |item: Kind| {
        let (label, color) = kind(item, theme);
        let label = if compact_pi {
            match item {
                Kind::Pi(PiCommandKind::Action) => "Act",
                Kind::Pi(PiCommandKind::Skill) => "Skill",
                Kind::Pi(PiCommandKind::Template) => "Tpl",
                Kind::Pi(PiCommandKind::Extension) => "Ext",
                Kind::Folder => "Dir",
                Kind::File => "File",
                _ => label,
            }
        } else {
            label
        };
        (label, color)
    };
    for item in &view.items {
        let width = display_width(item.label, 0)
            + item.suffix.map_or(0, |s| display_width(s, 0))
            + usize::from(item.is_import);
        label_max = label_max.max(width);
        if item.is_import {
            import_max = import_max.max(width);
        }
        detail_max = detail_max.max(item.detail.map_or(0, |s| display_width(s, 0)).min(30));
        kind_max = kind_max.max(display_width(kind_badge(item.kind).0, 0));
    }
    let desired_width = label_max + detail_max + usize::from(detail_max > 0) + kind_max + 5;
    let width = desired_width.clamp(17, 96).min(usize::from(pane.width)) as u16;
    let preferred_x = caret
        .x
        .saturating_sub(display_width(&view.prefix, 0) as u16 + 2);
    let x = preferred_x.clamp(pane.x, pane.right() - width);
    let y = if under { caret.y + 1 } else { caret.y - height };
    let rect = Rect::new(x, y, width, height);
    let normal = Style::default()
        .fg(theme.overlay_muted.into())
        .bg(theme.overlay_background.into());
    super::clear_overlay(frame, rect, theme);
    frame.render_widget(
        Block::bordered()
            .title(view.tab_hint)
            .style(normal)
            .border_style(Style::default().fg(theme.overlay_border.into())),
        rect,
    );
    let show_kind = usize::from(width) >= kind_max + 9;
    let available = usize::from(width - 4) - if show_kind { kind_max + 1 } else { 0 };
    // The import is part of the proposed edit, not optional type detail.
    let label_reserve = label_max.min(20).max(import_max);
    let detail_width = detail_max.min(available.saturating_sub(label_reserve + 1));
    let detail_width = if detail_width >= 5 { detail_width } else { 0 };
    let label_width = available - detail_width - usize::from(detail_width > 0);
    let matched = Style::default()
        .fg(theme.overlay_foreground.into())
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(theme.completion_detail.into());
    let offset = view.selected.saturating_sub(rows - 1);
    for (index, item) in view.items.iter().enumerate().skip(offset).take(rows) {
        let row = Rect::new(x + 1, y + 1 + (index - offset) as u16, width - 2, 1);
        let style = if index == view.selected {
            normal
                .bg(theme.selection.into())
                .add_modifier(Modifier::BOLD)
        } else {
            normal
        };
        let mut remaining = view.prefix.chars().peekable();
        let (label, mut cells, clipped) = fit(item.label, label_width);
        let mut spans = vec![Span::raw(" ")];
        for grapheme in label.graphemes(true) {
            let mut hit = false;
            for ch in grapheme.chars() {
                if remaining
                    .next_if(|wanted| {
                        if matches!(item.kind, Kind::Word) {
                            *wanted == ch
                        } else {
                            wanted.eq_ignore_ascii_case(&ch)
                        }
                    })
                    .is_some()
                {
                    hit = true;
                }
            }
            spans.push(Span::styled(
                grapheme,
                if hit { matched } else { Style::default() },
            ));
        }
        if clipped {
            spans.push(Span::raw("…"));
        } else if let Some(suffix) = item.suffix {
            let style = if item.is_import {
                if cells < label_width {
                    spans.push(Span::raw(" "));
                    cells += 1;
                }
                Style::default().fg(theme.overlay_muted.into())
            } else {
                muted
            };
            let (suffix, used, clipped) = fit(suffix, label_width - cells);
            spans.push(Span::styled(suffix, style));
            if clipped {
                spans.push(Span::styled("…", muted));
            }
            cells += used;
        }
        if detail_width > 0 {
            let (detail, used, clipped) = fit(item.detail.unwrap_or_default(), detail_width);
            spans.push(Span::raw(
                " ".repeat(label_width - cells + 1 + detail_width - used),
            ));
            spans.push(Span::styled(detail, muted));
            if clipped {
                spans.push(Span::styled("…", muted));
            }
            cells = label_width;
        }
        if show_kind {
            let (label, color) = kind_badge(item.kind);
            spans.push(Span::raw(" ".repeat(label_width - cells + 1)));
            spans.push(Span::styled(label, Style::default().fg(color.into())));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(style), row);
    }
    if view.items.len() > rows {
        let thumb = (rows * rows / view.items.len()).max(1);
        let top = offset * (rows - thumb) / (view.items.len() - rows);
        let style = normal.bg(theme.completion_scroll_thumb.into());
        for i in top..top + thumb {
            frame
                .buffer_mut()
                .set_stringn(rect.right() - 1, y + 1 + i as u16, " ", 1, style);
        }
    }
    let help = view.documentation.and_then(|(text, offset)| {
        paint_help(
            frame,
            pane,
            caret,
            Some(rect),
            ("Documentation", text, HelpViewport::Offset(offset)),
            true,
            theme,
        )
    });
    Some(help.map_or((rect, None), |(help, offset)| {
        (rect.union(help), Some(offset))
    }))
}

pub(super) fn paint_signature(
    frame: &mut Frame,
    pane: Rect,
    caret: Position,
    signature: Option<&str>,
    tab_hint: &str,
    theme: &Theme,
) -> Option<Rect> {
    let title = if signature.is_some() {
        format!("Signature · {tab_hint}")
    } else {
        "Arguments".to_owned()
    };
    paint_help(
        frame,
        pane,
        caret,
        None,
        (
            &title,
            signature.unwrap_or(tab_hint),
            HelpViewport::Offset(0),
        ),
        false,
        theme,
    )
    .map(|(rect, _)| rect)
}

pub(super) fn paint_read_only_help(
    frame: &mut Frame,
    pane: Rect,
    caret: Position,
    (title, text): (&str, &str),
    state: &mut crate::workspace::PreviewCursor,
    theme: &Theme,
) -> Option<Rect> {
    paint_help(
        frame,
        pane,
        caret,
        None,
        (title, text, HelpViewport::Preview(state)),
        true,
        theme,
    )
    .map(|(rect, _)| rect)
}

enum HelpViewport<'a> {
    Offset(usize),
    Preview(&'a mut crate::workspace::PreviewCursor),
}

fn paint_help(
    frame: &mut Frame,
    pane: Rect,
    caret: Position,
    menu: Option<Rect>,
    (title, text, viewport): (&str, &str, HelpViewport<'_>),
    wrap: bool,
    theme: &Theme,
) -> Option<(Rect, usize)> {
    let mut lines: Vec<_> = text.lines().collect();
    if lines.is_empty() || pane.width < 8 {
        return None;
    }
    let width = lines
        .iter()
        .map(|line| display_width(line, 0))
        .max()?
        .max(title.len())
        .saturating_add(4)
        .min(62)
        .min(usize::from(pane.width)) as u16;
    if wrap {
        let mut wrapped = Vec::new();
        for line in lines {
            let mut start = 0;
            let mut cells = 0;
            for (at, grapheme) in line.grapheme_indices(true) {
                let advance = display_width(grapheme, cells);
                if cells > 0 && cells + advance > usize::from(width - 4) {
                    wrapped.push(&line[start..at]);
                    start = at;
                    cells = 0;
                }
                cells += advance;
            }
            wrapped.push(&line[start..]);
        }
        lines = wrapped;
    }
    let height = lines.len().min(7) as u16 + 2;
    let x = caret.x.clamp(pane.x, pane.right() - width);
    let above = caret.y.min(menu.map_or(caret.y, |menu| menu.y));
    let below = (caret.y + 1).max(menu.map_or(caret.y + 1, |menu| menu.bottom()));
    let regions = [
        above.saturating_sub(pane.y),
        pane.bottom().saturating_sub(below),
    ];
    let rect = if let Some(menu) =
        menu.filter(|menu| pane.right().saturating_sub(menu.right()) >= width)
    {
        Rect::new(
            menu.right(),
            menu.y,
            width,
            height.min(pane.bottom() - menu.y),
        )
    } else if regions[0] >= 3 && (regions[0] >= height || regions[0] >= regions[1]) {
        let height = height.min(regions[0]);
        Rect::new(x, above - height, width, height)
    } else if regions[1] >= 3 {
        Rect::new(x, below, width, height.min(regions[1]))
    } else {
        return None;
    };
    if rect.height < 3 {
        return None;
    }
    let style = Style::default()
        .fg(theme.overlay_foreground.into())
        .bg(theme.overlay_background.into());
    super::clear_overlay(frame, rect, theme);
    let rows = usize::from(rect.height - 2);
    let border = Block::bordered()
        .title(title)
        .style(style)
        .border_style(Style::default().fg(theme.overlay_border.into()));
    frame.render_widget(border, rect);
    let offset = match viewport {
        HelpViewport::Offset(offset) => offset.min(lines.len().saturating_sub(rows)),
        HelpViewport::Preview(state) => {
            let (offset, cursor) = state.layout(lines.len(), rows);
            if let Some((row, column)) = cursor {
                let (text, _, _) = fit(lines[offset + row], usize::from(width - 4));
                super::preview::place_cursor(
                    frame,
                    Rect::new(rect.x + 2, rect.y + 1, width - 4, rect.height - 2),
                    row,
                    column,
                    text,
                    state,
                );
            }
            offset
        }
    };
    for (index, line) in lines.into_iter().skip(offset).take(rows).enumerate() {
        let (text, _, clipped) = fit(line, usize::from(width - 4));
        let spans = vec![
            Span::raw(" "),
            Span::raw(text),
            Span::raw(if clipped { "…" } else { "" }),
        ];
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(style),
            Rect::new(rect.x + 1, rect.y + 1 + index as u16, width - 2, 1),
        );
    }
    Some((rect, offset))
}
