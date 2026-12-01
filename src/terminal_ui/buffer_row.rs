use super::{Theme, Workspace, safe_text};
use crate::editing::columns::display_width;
use ratatui::{Frame, layout::Rect, style::Style};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

struct Label {
    name: String,
    marker: &'static str,
}

impl Label {
    fn width(&self) -> usize {
        display_width(&self.name, 0) + display_width(self.marker, 0) + 2
    }
}

fn rendered_name<'a>(
    document: &crate::document::Document,
    others: impl Iterator<Item = &'a Path> + Clone,
) -> Option<String> {
    let crate::document::rendered_markdown::Source::Local(path) =
        &document.rendered_markdown()?.source
    else {
        return document.rendered_label();
    };
    Some(format!(
        "{} [Rendered]",
        unique_suffix(path, others).to_string_lossy()
    ))
}

pub(super) fn paint(frame: &mut Frame, area: Rect, workspace: &Workspace, theme: &Theme) {
    let buffers: Vec<_> = workspace.open_buffers().collect();
    let labels: Vec<_> = buffers
        .iter()
        .map(|&(id, buffer)| {
            let terminal = workspace.terminal_label(id);
            let web = buffer.web_label();
            let read_only = terminal.is_some() || buffer.read_only_reason().is_some();
            let name = workspace
                .item_label(id)
                .or_else(|| web.map(str::to_owned))
                .or_else(|| {
                    let other_paths = buffers.iter().filter_map(|&(other, document)| {
                        (other != id)
                            .then_some(document.rendered_markdown())
                            .flatten()
                            .and_then(|rendered| match &rendered.source {
                                crate::document::rendered_markdown::Source::Local(path) => {
                                    Some(path.as_path())
                                }
                                _ => None,
                            })
                    });
                    rendered_name(buffer, other_paths)
                })
                .unwrap_or_else(|| {
                    buffer.path().map_or_else(
                        || format!("[No Name {id}]"),
                        |path| {
                            let others = buffers.iter().filter_map(|&(other, buffer)| {
                                (other != id).then(|| buffer.path()).flatten()
                            });
                            unique_suffix(path, others).to_string_lossy().into_owned()
                        },
                    )
                });
            Label {
                name: safe_text(&name),
                marker: match (buffer.is_dirty(), read_only) {
                    (true, true) => " + -",
                    (true, false) => " +",
                    (false, true) => " -",
                    (false, false) => "",
                },
            }
        })
        .collect();
    let focused = buffers.partition_point(|&(id, _)| id < workspace.active_document_id());
    let width = usize::from(area.width);
    let tabs: Vec<_> = workspace
        .tab_labels()
        .filter(|_| workspace.tab_count() > 1)
        .map(|(number, document, selected, dirty)| {
            let name = workspace
                .item_label(document)
                .or_else(|| {
                    let buffer = workspace.document_by_id(document)?;
                    buffer
                        .web_label()
                        .map(str::to_owned)
                        .or_else(|| rendered_name(buffer, std::iter::empty()))
                        .or_else(|| {
                            buffer
                                .path()?
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                        })
                })
                .unwrap_or_else(|| "[No Name]".into());
            let full = format!(
                " {number}: {}{} ",
                safe_text(&name),
                if dirty { " +" } else { "" }
            );
            let short = format!(" {number}{} ", if dirty { "+" } else { "" });
            (full, short, selected)
        })
        .collect();
    let full_width: usize = tabs
        .iter()
        .map(|(label, _, _)| display_width(label, 0))
        .sum();
    let tabs: Vec<_> = tabs
        .iter()
        .map(|(full, short, selected)| {
            (
                if full_width <= width / 2 {
                    full.as_str()
                } else {
                    short.as_str()
                },
                *selected,
            )
        })
        .collect();
    let tab_range = (tabs.len() > 1).then(|| visible_tabs(&tabs, width));
    let tab_width = tab_range.as_ref().map_or(0, |range| {
        tabs[range.clone()]
            .iter()
            .map(|(label, _)| display_width(label, 0))
            .sum()
    });
    let width = width - tab_width;
    let focused_width = labels[focused].width();
    // Retain as many preceding labels as fit without ever clipping out the focused label.
    let mut used = focused_width;
    let mut first = focused;
    while first > 0 && used + labels[first - 1].width() <= width {
        first -= 1;
        used += labels[first].width();
    }

    let base = Style::default()
        .fg(theme.foreground.into())
        .bg(theme.background.into());
    let inactive = base
        .fg(theme.picker_muted.into())
        .bg(theme.pane_separator.into());
    let row = frame.buffer_mut();
    row.set_style(area, base.bg(theme.status_background.into()));
    let buffer_right = area.right() - tab_width as u16;
    if let Some(range) = tab_range {
        let mut x = buffer_right;
        for (label, selected) in &tabs[range] {
            let style = if *selected { base } else { inactive };
            (x, _) = row.set_stringn(x, area.y, *label, display_width(label, 0), style);
        }
    }
    let mut x = area.x;
    for (index, label) in labels.iter().enumerate().skip(first) {
        let remaining = usize::from(buffer_right - x);
        let width = label.width();
        let style = if index == focused { base } else { inactive };
        if width > remaining {
            if index == focused {
                let marker_start = remaining.saturating_sub(display_width(label.marker, 0) + 1);
                row.set_style(Rect::new(x, area.y, remaining as u16, 1), style);
                if marker_start >= 2 {
                    let budget = marker_start - 1;
                    let mut name = identity_suffix(&label.name, budget);
                    if labels.iter().enumerate().any(|(other, label)| {
                        other != index && identity_suffix(&label.name, budget) == name
                    }) {
                        let id = format!("#{} ", buffers[index].0);
                        name = format!(
                            "{id}{}",
                            identity_suffix(&label.name, budget.saturating_sub(id.len()))
                        );
                    }
                    let (next, _) = row.set_stringn(x + 1, area.y, name, budget, style);
                    row.set_stringn(next, area.y, label.marker, remaining, style);
                } else {
                    row.set_stringn(x, area.y, "…", remaining, style);
                }
            }
            break;
        }
        (x, _) = row.set_stringn(
            x,
            area.y,
            format!(" {}{} ", label.name, label.marker),
            width,
            style,
        );
    }
}

pub(super) fn identity_suffix(text: &str, width: usize) -> String {
    if display_width(text, 0) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut cells = 1;
    let mut start = text.len();
    for (byte, grapheme) in text.grapheme_indices(true).rev() {
        cells += display_width(grapheme, 0);
        if cells > width {
            break;
        }
        start = byte;
    }
    format!("…{}", &text[start..])
}

fn visible_tabs(tabs: &[(&str, bool)], width: usize) -> std::ops::Range<usize> {
    let selected = tabs
        .iter()
        .position(|(_, selected)| *selected)
        .expect("one tab is active");
    let tab_width = |index: usize| display_width(tabs[index].0, 0);
    let mut used = tab_width(selected);
    if used > width {
        return 0..0;
    }
    let budget = used.max(width / 2);
    let mut start = selected;
    while start > 0 && used + tab_width(start - 1) <= budget {
        start -= 1;
        used += tab_width(start);
    }
    let mut end = selected + 1;
    while end < tabs.len() && used + tab_width(end) <= budget {
        used += tab_width(end);
        end += 1;
    }
    start..end
}

fn unique_suffix<'a, 'b>(
    path: &'a Path,
    others: impl Iterator<Item = &'b Path> + Clone,
) -> &'a Path {
    path.ancestors()
        .filter_map(|ancestor| path.strip_prefix(ancestor.parent()?).ok())
        .find(|suffix| !others.clone().any(|other| other.ends_with(suffix)))
        .unwrap_or(path)
}
