//! Prepared document geometry. Commands and paint share the viewport anchor;
//! paint reads the resulting rows and caret without changing the window's view.
use crate::{document::Document, editing::columns::cell_width};

use super::{DocumentId, DocumentView, PaneArea, scroll, wrap};

pub(super) fn gutter(document: &Document) -> u16 {
    (document.line_count().ilog10() as u16 + 2).min(8)
}

pub(super) fn text_width(document: &Document, width: u16) -> usize {
    usize::from(width.saturating_sub(gutter(document)))
}

pub(super) fn picture_rows(document: &Document, area: PaneArea, graphics: bool) -> u8 {
    if graphics
        && area.height >= 9
        && area.width >= 16
        && document.rendered_markdown().is_some_and(|rendered| {
            rendered
                .images
                .iter()
                .any(|image| image.standalone && image.picture.is_some())
        })
    {
        (area.height / 3).clamp(3, 9) as u8
    } else {
        0
    }
}

pub(crate) struct Viewport {
    key: Key,
    pub(crate) gutter: u16,
    pub(crate) caret: Option<(u16, u16)>,
    pub(crate) wrapped: Option<wrap::Layout>,
    pub(crate) horizontal_label: Option<usize>,
    pub(crate) horizontal_table: Option<std::ops::Range<usize>>,
}

impl Viewport {
    pub(crate) fn wraps_prose(&self) -> bool {
        self.key.wraps
    }

    pub(crate) fn height(&self) -> usize {
        self.key.height
    }

    pub(crate) fn picture_rows(&self) -> u8 {
        self.key.picture_rows
    }
}

// Reuse work across input and draw, particularly when a single logical line
// spans many rows. Include the anchors since commands can set them explicitly.
#[derive(PartialEq, Eq)]
struct Key {
    document: DocumentId,
    revision: u64,
    width: usize,
    height: usize,
    wraps: bool,
    picture_rows: u8,
    cursor: usize,
    block_column: Option<usize>,
    top_line: usize,
    wrap_top: Option<wrap::Start>,
    left_column: usize,
}

impl Key {
    fn new(
        view: &DocumentView,
        document: &Document,
        id: DocumentId,
        area: PaneArea,
        wraps: bool,
        picture_rows: u8,
    ) -> Self {
        Self {
            document: id,
            revision: document.revision(),
            width: text_width(document, area.width),
            height: usize::from(area.height),
            wraps,
            picture_rows,
            cursor: view.cursor,
            block_column: view.block_cursor_column(),
            top_line: view.top_line,
            wrap_top: view.wrap_top,
            left_column: view.left_column,
        }
    }
}

pub(super) enum ViewportTarget {
    Follow(Option<usize>),
    // For a Visual selection search, try the old top without scrolloff.
    VisibleSearchHit,
}

impl DocumentView {
    pub(crate) fn viewport(&self) -> Option<&Viewport> {
        self.viewport.as_ref()
    }

    pub(super) fn prepare_viewport_at(
        &mut self,
        document: &Document,
        id: DocumentId,
        area: PaneArea,
        wraps: bool,
        target: ViewportTarget,
        picture_rows: u8,
    ) -> bool {
        // A passive reveal can scroll an inactive view without taking its caret.
        let cursor = self.cursor;
        let keep_top = matches!(target, ViewportTarget::VisibleSearchHit);
        if let ViewportTarget::Follow(Some(anchor)) = target {
            self.cursor = anchor;
        }
        let mut key = Key::new(self, document, id, area, wraps, picture_rows);
        if self
            .viewport
            .as_ref()
            .is_some_and(|viewport| viewport.key == key)
        {
            self.cursor = cursor;
            return true;
        }
        let gutter = gutter(document);
        let mut wrapped = None;
        let mut horizontal_label = None;
        let mut horizontal_table = None;
        let caret = if key.width == 0 || key.height == 0 {
            if keep_top {
                return false;
            }
            None
        } else if wraps || key.picture_rows > 0 {
            let Some(layout) = self.wrap_viewport(
                document,
                key.width,
                key.height,
                key.picture_rows,
                wraps,
                keep_top,
            ) else {
                return false;
            }; // Only a VisibleSearchHit can fail; it has no passive anchor.
            let top = layout.rows[0].start;
            self.top_line = top.line;
            self.wrap_top = Some(top);
            let row = layout.rows[layout.caret_row];
            let line_start = document.line_start(row.start.line);
            let label = document
                .rendered_markdown()
                .is_some_and(|rendered| rendered.image_at_row(line_start).is_some());
            if wraps && row.horizontal {
                horizontal_table = document
                    .rendered_markdown()
                    .and_then(|rendered| rendered.table_at(line_start))
                    .map(|table| table.range.clone());
            }
            let column = if wraps && !label && !row.horizontal {
                layout.caret_column
            } else {
                if wraps && label {
                    horizontal_label = Some(layout.caret_row);
                }
                self.fit_horizontal(document, key.width)
            };
            let caret = Some((gutter + column as u16, layout.caret_row as u16));
            wrapped = Some(layout);
            caret
        } else {
            let (column, row) = if keep_top {
                let line = document.line_of(self.cursor);
                let Some(row) = line
                    .checked_sub(self.top_line)
                    .filter(|row| *row < key.height)
                else {
                    return false;
                };
                (self.fit_horizontal(document, key.width), row)
            } else {
                self.fit_unwrapped(document, key.width, key.height)
            };
            Some((gutter + column as u16, row as u16))
        };
        self.cursor = cursor;
        key.top_line = self.top_line;
        key.wrap_top = self.wrap_top;
        key.left_column = self.left_column;
        self.viewport = Some(Viewport {
            key,
            gutter,
            caret,
            wrapped,
            horizontal_label,
            horizontal_table,
        });
        true
    }

    pub(super) fn prepared_wrap(
        &self,
        document: &Document,
        id: DocumentId,
        area: PaneArea,
    ) -> Option<&wrap::Layout> {
        let viewport = self.viewport.as_ref()?;
        self.prepared_rows(document, id, area, true, viewport.key.picture_rows)
    }

    pub(super) fn prepared_rows(
        &self,
        document: &Document,
        id: DocumentId,
        area: PaneArea,
        wraps: bool,
        picture_rows: u8,
    ) -> Option<&wrap::Layout> {
        self.prepared_viewport(document, id, area, wraps, picture_rows)?
            .wrapped
            .as_ref()
    }

    pub(super) fn prepared_viewport(
        &self,
        document: &Document,
        id: DocumentId,
        area: PaneArea,
        wraps: bool,
        picture_rows: u8,
    ) -> Option<&Viewport> {
        let viewport = self.viewport.as_ref()?;
        (viewport.key == Key::new(self, document, id, area, wraps, picture_rows))
            .then_some(viewport)
    }

    pub fn ensure_visible(&mut self, document: &Document, width: usize, height: usize) {
        if width > 0 && height > 0 {
            self.fit_unwrapped(document, width, height);
        }
    }

    fn fit_unwrapped(
        &mut self,
        document: &Document,
        width: usize,
        height: usize,
    ) -> (usize, usize) {
        let line = document.line_of(self.cursor);
        self.top_line =
            scroll::follow_cursor(self.top_line, line, height, document.line_count() - 1);
        (self.fit_horizontal(document, width), line - self.top_line)
    }

    fn fit_horizontal(&mut self, document: &Document, width: usize) -> usize {
        let line = document.line_of(self.cursor);
        if document.annotation_on_line(line).is_some() {
            self.left_column = 0;
            return 0;
        }
        let text_column = self.text_cursor_column(document, line);
        let column = self.block_cursor_column().unwrap_or(text_column);
        let mut visible = column..column + 1;
        if self.cursor < document.line_end(line) {
            let grapheme = document.slice(self.cursor..document.next_grapheme(self.cursor));
            let cells = cell_width(&grapheme, text_column);
            let span = text_column..text_column + cells;
            // Keep the entire grapheme in view if it fits. Otherwise preserve
            // the caret cell, including a virtual block column beyond EOL.
            if cells <= width && span.contains(&column) {
                visible = span;
            }
        }
        self.left_column = self
            .left_column
            .clamp(visible.end.saturating_sub(width), visible.start);
        column - self.left_column
    }
}
