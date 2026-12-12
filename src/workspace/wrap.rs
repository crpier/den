//! Screen rows for prose. Buffer positions and editing columns remain logical.
use std::{collections::VecDeque, path::Path};

use unicode_segmentation::UnicodeSegmentation;

use crate::{document::Document, editing::columns::cell_width};

use super::{DocumentView, scroll::cursor_context};

pub(crate) mod table;

pub(crate) fn enabled(path: Option<&Path>) -> bool {
    path.is_some_and(|path| {
        matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("md" | "markdown")
        ) || matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some(
                "COMMIT_EDITMSG"
                    | "MERGE_MSG"
                    | "TAG_EDITMSG"
                    | "NOTES_EDITMSG"
                    | "EDIT_DESCRIPTION"
            )
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Start {
    pub line: usize,
    pub byte: usize,
    pub column: usize,
    // Zero is a caret row; higher values are picture-only rows.
    pub picture_row: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub start: Start,
    pub end: usize,
    /// Total row capacity, including continuation indent but not the gutter.
    pub width: usize,
    pub indent: usize,
    pub last: bool,
    pub horizontal: bool,
    pub(crate) table_band: Option<usize>,
}

struct LineRows<'a> {
    text: &'a str,
    next: Option<Start>,
    width: usize,
    indent: usize,
    eol_caret: bool,
    word_wrap: bool,
}

fn breakable_space(grapheme: &str) -> bool {
    let mut chars = grapheme.chars();
    matches!(
        chars.next(),
        Some(
            ' '
            | '\t'
            | '\u{1680}'
            | '\u{2000}'..='\u{2006}'
            | '\u{2008}'..='\u{200a}'
            | '\u{205f}'
            | '\u{3000}',
        )
    ) && chars.next().is_none()
}

impl Iterator for LineRows<'_> {
    type Item = Row;

    fn next(&mut self) -> Option<Row> {
        let start = self.next.take()?;
        let indent = if start.byte == 0 { 0 } else { self.indent };
        let width = self.width - indent;
        let mut end = start;
        let mut boundary = None;
        let mut seen_word = false;
        let mut previous_space = false;
        let mut graphemes = self.text[start.byte..].graphemes(true).peekable();
        while let Some(g) = graphemes.next() {
            let space = self.word_wrap && breakable_space(g);
            let cells = cell_width(g, end.column);
            if end.byte != start.byte && end.column - start.column + cells > width {
                if !space && !previous_space {
                    end = boundary.unwrap_or(end);
                }
                break;
            }
            end.byte += g.len();
            end.column += cells;
            if space && seen_word {
                // Keep the separator in the preceding row so byte ranges
                // and selection remain contiguous across the soft break.
                boundary = Some(end);
            }
            seen_word |= !space;
            previous_space = space;
            if end.column - start.column >= width {
                if let Some(break_at) = boundary
                    && !space
                    && graphemes.peek().is_some_and(|next| !breakable_space(next))
                {
                    end = break_at;
                }
                break;
            }
        }
        let last =
            end.byte == self.text.len() && (!self.eol_caret || end.column - start.column < width);
        if !last {
            self.next = Some(end);
        }
        Some(Row {
            start,
            end: end.byte,
            width: self.width,
            indent,
            last,
            horizontal: false,
            table_band: None,
        })
    }
}

fn line_rows(
    text: &str,
    line: usize,
    width: usize,
    eol_caret: bool,
    word_wrap: bool,
) -> LineRows<'_> {
    // Like the reference's breakindent, leave at least twenty cells for
    // content before carrying leading indentation onto continuation rows.
    let max_indent = width.saturating_sub(20);
    let mut indent = 0;
    for &byte in text.as_bytes() {
        if indent >= max_indent {
            break;
        }
        match byte {
            b' ' => indent += 1,
            b'\t' => indent += cell_width("\t", indent),
            _ => break,
        }
    }
    LineRows {
        text,
        next: Some(Start {
            line,
            byte: 0,
            column: 0,
            picture_row: 0,
        }),
        width,
        indent: indent.min(max_indent),
        eol_caret,
        word_wrap,
    }
}

fn projected_rows<'a>(
    document: &Document,
    text: &'a str,
    line: usize,
    width: usize,
    eol: bool,
    picture_rows: u8,
    wrap_prose: bool,
) -> impl Iterator<Item = Row> + 'a {
    let folded = document.annotation_on_line(line).is_some();
    let (picture, word_wrap, table) =
        document
            .rendered_markdown()
            .map_or((None, false, false), |rendered| {
                let line_start = document.line_start(line);
                let table = rendered.table_at(line_start).is_some();
                (
                    rendered.image_at_row(line_start),
                    !table && !rendered.verbatim_at(line_start),
                    table,
                )
            });
    let table_layout = (wrap_prose && table)
        .then(|| table::WrappedLine::new(document, line, width))
        .flatten();
    let count = picture.map_or(u8::from(!wrap_prose || table || folded), |image| {
        1 + if image.picture.is_some() {
            picture_rows
        } else {
            0
        }
    });
    let text_rows =
        line_rows(text, line, width, eol, word_wrap).take(if count == 0 { usize::MAX } else { 0 });
    let count = if table_layout.is_some() { 0 } else { count };
    let single_rows = (0..count).map(move |picture_row| Row {
        start: Start {
            line,
            byte: 0,
            column: 0,
            picture_row,
        },
        end: text.len(),
        width,
        indent: 0,
        last: true,
        horizontal: table,
        table_band: None,
    });
    text_rows
        .chain(single_rows)
        .chain(table_layout.into_iter().flat_map(move |table| {
            (0..table.bands()).map(move |band| table.row(line, text.len(), band))
        }))
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn rendered_prose_wraps_at_spaces_without_losing_bytes_or_splitting_graphemes() {
        let rows = |text, width| {
            line_rows(text, 0, width, false, true)
                .map(|row| &text[row.start.byte..row.end])
                .collect::<Vec<_>>()
        };
        assert_eq!(rows("one two three", 8), ["one two ", "three"]);
        assert_eq!(rows("one two three", 9), ["one two ", "three"]);
        assert_eq!(rows("one two three", 7), ["one two", " three"]);
        assert_eq!(rows("a superlong end", 5), ["a ", "super", "long ", "end"]);
        assert_eq!(rows("a e\u{301}👩‍💻", 4), ["a ", "e\u{301}👩‍💻"]);
        assert_eq!(rows("a\u{2003}bc def", 3), ["a\u{2003}", "bc ", "def"]);
        assert_eq!(rows("aa bb\u{a0}cc", 4), ["aa ", "bb\u{a0}c", "c"]);
        assert_eq!(rows("abc\tdef ghi", 9).concat(), "abc\tdef ghi");
    }

    #[test]
    fn rendered_prose_and_code_use_the_full_width_with_different_break_strategies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        let text = "abcd ".repeat(26) + "end";
        let label = format!("![{}](missing.png)", "label ".repeat(20));
        std::fs::write(&path, format!("{text}\n\n```\n{text}\n```\n\n{label}")).unwrap();
        let document = crate::document::rendered_markdown::read(path).unwrap();
        let first = |document: &Document, line, width, wraps| {
            let text = document.line(line);
            projected_rows(document, &text, line, width, false, 0, wraps)
                .next()
                .unwrap()
        };
        assert_eq!(first(&document, 0, 117, true).end, 115);
        assert_eq!(first(&document, 0, 62, true).end, 60);
        assert_eq!(first(&document, 0, 117, false).end, text.len());
        assert_eq!(first(&document, 2, 117, true).end, 117);
        assert_eq!(first(&document, 2, 62, true).end, 62);
        assert_eq!(first(&document, 2, 117, false).end, text.len());
        let photo_line = document.line_count() - 1;
        assert!(first(&document, photo_line, 117, true).end > 117);
        assert_eq!(first(&Document::from_text(&text), 0, 117, true).end, 117);
        let (_, next) = step(&document, 0, 117, 1, true).unwrap();
        assert_eq!(next.start.byte, 115);
    }
}

struct Around {
    rows: Vec<Row>,
    cursor: usize,
}

/// Keep only the nearby rows, even for a paragraph much taller than the window.
fn around(
    document: &Document,
    cursor: usize,
    width: usize,
    before: usize,
    after: usize,
    picture_rows: u8,
    wrap_prose: bool,
) -> Around {
    let line = document.line_of(cursor);
    let mut offset = cursor - document.line_start(line);
    let text = document.line(line);
    offset = offset.min(text.len());
    let mut iter = projected_rows(
        document,
        &text,
        line,
        width,
        offset == text.len(),
        picture_rows,
        wrap_prose,
    );
    let table_band = wrap_prose
        .then(|| table::WrappedLine::new(document, line, width))
        .flatten()
        .map(|table| table.position(document, cursor).0);
    let mut preceding = VecDeque::new();
    let current = loop {
        let row = iter.next().expect("every line has a final screen row");
        if row.table_band.map_or(offset < row.end || row.last, |band| {
            Some(band) == table_band
        }) {
            break row;
        }
        if before != 0 {
            if preceding.len() == before {
                preceding.pop_front();
            }
            preceding.push_back(row);
        }
    };
    for previous in (0..line).rev() {
        let remaining = before - preceding.len();
        if remaining == 0 {
            break;
        }
        let text = document.line(previous);
        let mut tail = VecDeque::new();
        for row in projected_rows(
            document,
            &text,
            previous,
            width,
            false,
            picture_rows,
            wrap_prose,
        ) {
            if tail.len() == remaining {
                tail.pop_front();
            }
            tail.push_back(row);
        }
        for row in tail.into_iter().rev() {
            preceding.push_front(row);
        }
    }
    let cursor = preceding.len();
    let mut rows: Vec<_> = preceding.into();
    rows.push(current);
    rows.extend(iter.take(after));
    for following in line + 1..document.line_count() {
        let remaining = (cursor + 1 + after) - rows.len();
        if remaining == 0 {
            break;
        }
        let text = document.line(following);
        rows.extend(
            projected_rows(
                document,
                &text,
                following,
                width,
                false,
                picture_rows,
                wrap_prose,
            )
            .take(remaining),
        );
    }
    Around { rows, cursor }
}

pub(crate) struct Layout {
    pub rows: Vec<Row>,
    pub caret_row: usize,
    pub caret_column: usize,
}

impl Layout {
    pub(super) fn step(&self, count: usize, down: bool) -> Option<Row> {
        let skip = count.checked_sub(1)?;
        if down {
            self.rows[self.caret_row + 1..]
                .iter()
                .filter(|row| row.start.picture_row == 0)
                .nth(skip)
                .copied()
        } else {
            self.rows[..self.caret_row]
                .iter()
                .rev()
                .filter(|row| row.start.picture_row == 0)
                .nth(skip)
                .copied()
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Goal {
    pub width: usize,
    pub preferred_cell: usize,
    pub cursor: usize,
    // A mode change can move the painted caret without changing the byte.
    pub landed_cell: usize,
    pub revision: u64,
}

impl DocumentView {
    /// Fit the caret and its context in display rows, retaining the prior top
    /// segment if it still fits. `top_line` remains the logical line.
    pub(super) fn wrapped_rows(
        &self,
        document: &Document,
        width: usize,
        height: usize,
        picture_rows: u8,
        wrap_prose: bool,
    ) -> Layout {
        self.wrap_viewport(document, width, height, picture_rows, wrap_prose, false)
            .expect("following the caret always fits")
    }

    pub(super) fn wrap_viewport(
        &self,
        document: &Document,
        width: usize,
        height: usize,
        picture_rows: u8,
        wrap_prose: bool,
        keep_top: bool,
    ) -> Option<Layout> {
        let Around { mut rows, cursor } = around(
            document,
            self.cursor,
            width,
            height - 1,
            height - 1,
            picture_rows,
            wrap_prose,
        );
        let (above, below) = cursor_context(height);
        let earliest = cursor
            .saturating_sub(height - 1 - below)
            .min(rows.len().saturating_sub(height));
        let latest = cursor.saturating_sub(above);
        let old = self
            .wrap_top
            .filter(|start| start.line == self.top_line)
            .unwrap_or(Start {
                line: self.top_line,
                byte: 0,
                column: 0,
                picture_row: 0,
            });
        let index = if keep_top {
            let index = rows.binary_search_by_key(&old, |row| row.start).ok()?;
            if cursor < index || cursor - index >= height {
                return None;
            }
            index
        } else {
            rows.partition_point(|row| row.start <= old)
                .saturating_sub(1)
                .clamp(earliest, latest)
        };
        let caret_column = if wrap_prose {
            caret_cell(document, self, rows[cursor])
        } else {
            0
        };
        rows.truncate(index + height);
        rows.drain(..index);
        Some(Layout {
            rows,
            caret_row: cursor - index,
            caret_column,
        })
    }
}

pub(super) fn top_for(document: &Document, cursor: usize, width: usize, before: usize) -> Start {
    around(document, cursor, width, before, 0, 0, true).rows[0].start
}

pub(super) fn page_target(
    document: &Document,
    cursor: usize,
    width: usize,
    distance: usize,
    down: bool,
    picture_rows: u8,
    wrap_prose: bool,
) -> usize {
    let (before, after) = if down {
        (0, distance + usize::from(picture_rows))
    } else {
        (distance, 0)
    };
    let layout = around(
        document,
        cursor,
        width,
        before,
        after,
        picture_rows,
        wrap_prose,
    );
    let from = layout.rows[layout.cursor];
    let index = if down {
        distance.min(layout.rows.len() - 1)
    } else {
        0
    };
    let mut target = layout.rows[index];
    if target.start.picture_row != 0 {
        if target.start.line == from.start.line {
            // A short half-page must still make progress past its own photo.
            let Some(next) = layout.rows[index + 1..]
                .iter()
                .find(|row| row.start.picture_row == 0)
            else {
                return cursor;
            };
            target = *next;
        } else {
            return document.line_start(target.start.line);
        }
    }
    let cell = from.indent + column_in_row(document, cursor, from);
    at_cell(document, target, cell).text
}

/// Walk only towards the target, stopping at the first or last document row.
pub(super) fn step(
    document: &Document,
    cursor: usize,
    width: usize,
    distance: usize,
    down: bool,
) -> Option<(Row, Row)> {
    let Around { rows, cursor } = if down {
        around(document, cursor, width, 0, distance, 0, true)
    } else {
        around(document, cursor, width, distance, 0, 0, true)
    };
    let target = if down { rows.len() - 1 } else { 0 };
    (target != cursor).then(|| (rows[cursor], rows[target]))
}

pub(super) fn caret_cell(document: &Document, view: &DocumentView, row: Row) -> usize {
    if document.annotation_on_line(row.start.line).is_some() {
        return 0;
    }
    if row.table_band.is_some() {
        return column_in_row(document, view.cursor, row);
    }
    let cell = row.indent
        + view.block_cursor_column().map_or_else(
            || column_in_row(document, view.cursor, row),
            |column| column.saturating_sub(row.start.column),
        );
    if row.horizontal {
        cell
    } else {
        cell.min(row.width - 1)
    }
}

pub(super) struct Destination {
    pub text: usize,
    pub block: Option<BlockEndpoint>,
}

pub(super) struct BlockEndpoint {
    pub byte: usize,
    pub column: usize,
}

pub(super) fn at_cell(document: &Document, row: Row, cell: usize) -> Destination {
    let start = document.line_start(row.start.line);
    if document.annotation_on_line(row.start.line).is_some() {
        return Destination {
            text: start,
            block: None,
        };
    }
    if let Some(band) = row.table_band
        && let Some(table) = table::WrappedLine::new(document, row.start.line, row.width)
    {
        let offset = table.at_cell(document, band, cell);
        return Destination {
            text: offset,
            block: Some(BlockEndpoint {
                byte: offset,
                column: crate::editing::columns::display_width(&document.slice(start..offset), 0),
            }),
        };
    }
    let column = cell.saturating_sub(row.indent);
    let goal = row.start.column + column;
    let base = start + row.start.byte;
    let text = document.slice(base..start + row.end);
    let mut cells = 0;
    let mut offset = base;
    for (byte, g) in text.grapheme_indices(true) {
        offset = base + byte;
        cells += cell_width(g, row.start.column + cells);
        if cells > column {
            return Destination {
                text: offset,
                block: Some(BlockEndpoint {
                    byte: offset,
                    column: goal,
                }),
            };
        }
    }
    // A block can keep a virtual endpoint beyond logical EOL, but not in a
    // gap left by a wide grapheme on a nonfinal continuation.
    Destination {
        text: offset,
        block: row.last.then_some(BlockEndpoint {
            byte: start + row.end,
            column: goal,
        }),
    }
}

fn column_in_row(document: &Document, cursor: usize, row: Row) -> usize {
    if row.table_band.is_some()
        && let Some(table) = table::WrappedLine::new(document, row.start.line, row.width)
    {
        return table.position(document, cursor).1;
    }
    if document.annotation_on_line(row.start.line).is_some() {
        return 0;
    }
    let start = document.line_start(row.start.line) + row.start.byte;
    crate::editing::columns::display_width(&document.slice(start..cursor), row.start.column)
}
