//! Pi image layout and presentation. Original snapshots never reach the renderer.
use std::sync::{Arc, Weak};

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Block, Paragraph},
};

use crate::{
    document::{Document, ImageReference, RichPart},
    theme::Theme,
};

use super::{clear_overlay, history_label, pictures, safe_text};

#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<CachedImage>,
}

struct CachedImage {
    source: Weak<[u8]>,
    thumbnail: Arc<[u8]>,
    preview: Arc<[u8]>,
}

impl Cache {
    pub(super) fn remember(
        &mut self,
        image: &ImageReference,
        thumbnail: Arc<[u8]>,
        preview: Arc<[u8]>,
    ) {
        self.entries.push(CachedImage {
            source: Arc::downgrade(&image.bytes),
            thumbnail,
            preview,
        });
    }

    pub(super) fn prune(&mut self) {
        self.entries.retain(|entry| entry.source.strong_count() > 0);
    }

    fn get(&self, image: &ImageReference) -> Option<&CachedImage> {
        self.entries
            .iter()
            .find(|entry| std::ptr::addr_eq(entry.source.as_ptr(), Arc::as_ptr(&image.bytes)))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Graphics<'a> {
    pub(super) cache: &'a Cache,
    pub(super) cell_aspect: f64,
}

pub(super) fn cell_aspect(size: ratatui_termina::termina::WindowSize) -> Option<f64> {
    let (width, height) = (size.pixel_width?, size.pixel_height?);
    if width == 0 || height == 0 || size.cols == 0 || size.rows == 0 {
        return None;
    }
    Some((f64::from(width) * f64::from(size.rows)) / (f64::from(height) * f64::from(size.cols)))
}

pub(super) fn strip(
    frame: &mut Frame<'_>,
    area: Rect,
    document: &Document,
    caret: Option<usize>,
    graphics: Graphics<'_>,
    placements: &mut Vec<pictures::Placement>,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let images: Vec<_> = document
        .rich_spans()
        .iter()
        .filter_map(|span| match &span.part {
            RichPart::Image(image) => Some((span, image)),
            _ => None,
        })
        .collect();
    if images.is_empty() {
        return;
    }
    let selected = caret.and_then(|caret| {
        images
            .iter()
            .position(|(span, _)| span.range.contains(&caret))
    });
    // Keep a single ordered row. If it overflows, slide it just enough to
    // include the caret's attachment, while keeping the main caret unchanged.
    let visible = images.len().min(usize::from(area.width / 12).max(1));
    let start = selected.map_or(0, |index| (index + 1).saturating_sub(visible));
    let width = (area.width / visible as u16).min(24);
    for (index, (_, image)) in images.iter().enumerate().skip(start).take(visible) {
        let x = area.x + (index - start) as u16 * width;
        let number = format!("{}/{} ", index + 1, images.len());
        let title = image.filename.as_deref().unwrap_or("Clipboard");
        let title = history_label(
            &safe_text(title),
            usize::from(width).saturating_sub(number.len() + 1),
        );
        let selected = selected == Some(index);
        let mut style = Style::default().fg(theme.syntax.operator.into());
        if selected {
            style = style
                .fg(theme.picker_accent.into())
                .bg(theme.picker_selection.into())
                .bold();
        }
        frame
            .buffer_mut()
            .set_style(Rect::new(x, area.y, width - 1, 1), style);
        frame.buffer_mut().set_stringn(
            x,
            area.y,
            format!("{number}{title}"),
            usize::from(width - 1),
            style,
        );
        if let (Some(media), Some(size)) = (graphics.cache.get(image), image.pixel_size) {
            let available = Rect::new(x, area.y + 1, width - 1, area.height - 1);
            let rect = fit(available, size, graphics.cell_aspect);
            pictures::place_png(placements, rect, &media.thumbnail, None);
        }
    }
}

pub(super) fn enlarged(
    frame: &mut Frame<'_>,
    area: Rect,
    image: &ImageReference,
    graphics: Option<Graphics<'_>>,
    placements: Option<&mut Vec<pictures::Placement>>,
    theme: &Theme,
) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let width = area
        .width
        .saturating_sub(4)
        .max(14.min(area.width))
        .min(108);
    let height = area
        .height
        .saturating_sub(2)
        .max(5.min(area.height))
        .min(30);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    clear_overlay(frame, rect, theme);
    let title = image.filename.as_deref().unwrap_or("Clipboard image");
    let title = history_label(&safe_text(title), usize::from(width.saturating_sub(4)));
    let inner = if width >= 8 && height >= 3 {
        let block = Block::bordered()
            .border_style(Style::default().fg(theme.overlay_border.into()))
            .title(Line::styled(
                format!(" {title} "),
                Style::default().fg(theme.picker_accent.into()).bold(),
            ));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        inner
    } else {
        rect
    };
    let (meta, asset) = graphics.map_or(
        ("Image preview needs a graphics terminal", None),
        |graphics| {
            (
                "No preview available",
                graphics
                    .cache
                    .get(image)
                    .map(|media| (media, graphics.cell_aspect)),
            )
        },
    );
    let details = image.pixel_size.map_or_else(
        || "Esc Close".into(),
        |(w, h)| format!("Esc Close · {w}×{h} · {}", image.mime_type),
    );
    let end = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    frame.render_widget(
        Paragraph::new(details).style(Style::default().fg(theme.syntax.operator.into())),
        end,
    );
    let available = Rect {
        height: inner.height - 1,
        ..inner
    };
    if let Some(placements) = placements {
        // Previews are modal: don't show other graphics through their edges or
        // beneath a centered overlay that happens not to cover the draft strip.
        placements.clear();
        if let (Some((media, aspect)), Some(size)) = (asset, image.pixel_size) {
            let picture = fit(available, size, aspect);
            pictures::place_png(
                placements,
                picture,
                &media.preview,
                Some(theme.overlay_background.into()),
            );
            return Some(rect);
        }
    }
    if !available.is_empty() {
        frame.render_widget(
            Paragraph::new(meta).style(Style::default().fg(theme.overlay_muted.into())),
            available,
        );
    }
    Some(rect)
}

fn fit(area: Rect, size: (u32, u32), cell_aspect: f64) -> Rect {
    if area.is_empty() || size.0 == 0 || size.1 == 0 {
        return Rect::default();
    }
    let columns_per_row = f64::from(size.0) / f64::from(size.1) / cell_aspect;
    let columns = (f64::from(area.height) * columns_per_row)
        .round()
        .clamp(1.0, f64::from(area.width)) as u16;
    let rows = (f64::from(columns) / columns_per_row)
        .round()
        .clamp(1.0, f64::from(area.height)) as u16;
    Rect::new(
        area.x + (area.width - columns) / 2,
        area.y + (area.height - rows) / 2,
        columns,
        rows,
    )
}

#[cfg(test)]
mod tests;
