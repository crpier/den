//! Wrap each Markdown cell independently, keeping all offsets in the shared document.
use std::ops::Range;

use pulldown_cmark::Alignment;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    document::Document,
    editing::columns::{cell_width, display_width},
};

use super::{Row, Start, line_rows};

pub(crate) struct WrappedLine {
    start: usize,
    width: usize,
    natural_width: usize,
    columns: Vec<Column>,
    bands: usize,
    rule: bool,
}

struct Column {
    x: usize,
    width: usize,
    area_start: usize,
    text: Range<usize>,
    fragments: Vec<Fragment>,
}

pub(crate) struct Fragment {
    pub(crate) text: Range<usize>,
    pub(crate) x: usize,
    pub(crate) width: usize,
    pub(crate) logical_column: usize,
}

impl WrappedLine {
    pub(crate) fn new(document: &Document, line: usize, width: usize) -> Option<Self> {
        let start = document.line_start(line);
        let table = document.rendered_markdown()?.table_at(start)?;
        let rails = table.widths.len().saturating_sub(1) * 3;
        let widths = fit_columns(&table.widths, width.checked_sub(rails)?)?;
        let cells = table
            .lines
            .get(
                table
                    .lines
                    .binary_search_by_key(&start, |line| line.start)
                    .ok()?,
            )?
            .cells
            .as_deref();
        let mut x = 0;
        let mut logical_x = 0;
        let mut bands = 1;
        let columns = widths
            .into_iter()
            .zip(&table.widths)
            .zip(&table.alignments)
            .enumerate()
            .map(|(index, ((width, natural), alignment))| {
                let cell = cells.and_then(|cells| cells.get(index));
                let text = cell.map_or(start..start, |cell| cell.text.clone());
                let area_start = cell.map_or(start, |cell| cell.area_start);
                let mut fragments = Vec::new();
                if !text.is_empty() {
                    let content = document.slice(text.clone());
                    let logical_column = logical_x + text.start - area_start; // leading padding is ASCII
                    fragments.extend(line_rows(&content, line, width, false, true).map(|row| {
                        let cells =
                            (display_width(&content[row.start.byte..row.end], 0)).min(width);
                        let pad = match alignment {
                            Alignment::Center => (width - cells) / 2,
                            Alignment::Right => width - cells,
                            _ => 0,
                        };
                        Fragment {
                            text: text.start + row.start.byte..text.start + row.end,
                            x: x + pad,
                            width: cells,
                            logical_column: logical_column + row.start.column,
                        }
                    }));
                }
                bands = bands.max(fragments.len());
                let column = Column {
                    x,
                    width,
                    area_start,
                    text,
                    fragments,
                };
                x += width + 3;
                logical_x += natural + 3;
                column
            })
            .collect();
        Some(Self {
            start,
            width,
            natural_width: logical_x.saturating_sub(3),
            columns,
            bands,
            rule: cells.is_none(),
        })
    }

    pub(super) fn bands(&self) -> usize {
        self.bands
    }

    pub(super) fn row(&self, line: usize, end: usize, band: usize) -> Row {
        // The first nonempty fragment advances strictly as continuations
        // exhaust columns from left to right. Keep the viewport anchor in
        // the document, rather than in a width-dependent band number.
        let byte = if band == 0 {
            0
        } else {
            self.fragments(band)
                .next()
                .expect("a continuation has text")
                .text
                .start
                - self.start
        };
        Row {
            start: Start {
                line,
                byte,
                column: 0,
                picture_row: 0,
            },
            end,
            width: self.width,
            indent: 0,
            last: band + 1 == self.bands,
            horizontal: false,
            table_band: Some(band),
        }
    }

    pub(crate) fn fragments(&self, band: usize) -> impl Iterator<Item = &Fragment> {
        self.columns
            .iter()
            .filter_map(move |col| col.fragments.get(band))
    }

    pub(crate) fn separators(&self) -> impl Iterator<Item = usize> {
        self.columns.iter().skip(1).map(|col| col.x - 2)
    }

    pub(crate) fn rule(&self) -> bool {
        self.rule
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    pub(super) fn position(&self, document: &Document, offset: usize) -> (usize, usize) {
        if self.rule {
            return (
                0,
                rule_cell(self.start, offset, self.width, self.natural_width),
            );
        }
        let index = self
            .columns
            .partition_point(|col| col.area_start <= offset)
            .saturating_sub(1);
        let col = &self.columns[index];
        if offset < col.text.start {
            return (0, col.x);
        }
        let band = col
            .fragments
            .partition_point(|fragment| fragment.text.end <= offset)
            .min(col.fragments.len().saturating_sub(1));
        if let Some(fragment) = col.fragments.get(band) {
            let end = offset.min(fragment.text.end);
            let cells = display_width(&document.slice(fragment.text.start..end), 0);
            (band, (fragment.x + cells).min(col.x + col.width - 1))
        } else {
            (0, col.x)
        }
    }

    pub(super) fn at_cell(&self, document: &Document, band: usize, cell: usize) -> usize {
        if self.rule {
            return rule_offset(self.start, cell, self.width, self.natural_width);
        }
        let Some(fragment) = self.fragments(band).min_by_key(|fragment| {
            if cell < fragment.x {
                fragment.x - cell
            } else {
                cell.saturating_sub(fragment.x + fragment.width.saturating_sub(1))
            }
        }) else {
            return self.start;
        };
        let text = document.slice(fragment.text.clone());
        let mut column = fragment.x;
        let mut offset = fragment.text.start;
        for (byte, grapheme) in text.grapheme_indices(true) {
            offset = fragment.text.start + byte;
            column += cell_width(grapheme, column);
            if column > cell {
                break;
            }
        }
        offset
    }
}

/// The buffer still contains its nowrap padding and rails. For character
/// motion in a reflowed data row, traverse actual cell text in buffer order.
pub(in crate::workspace) fn horizontal_target(
    document: &Document,
    offset: usize,
    width: usize,
    right: bool,
) -> Option<usize> {
    let line = document.line_of(offset);
    let start = document.line_start(line);
    let table = document.rendered_markdown()?.table_at(start)?;
    let available = width.checked_sub(table.widths.len().saturating_sub(1) * 3)?;
    if !can_reflow(&table.widths, available) {
        return None;
    }
    let row = &table.lines[table
        .lines
        .binary_search_by_key(&start, |line| line.start)
        .ok()?];
    let Some(cells) = row.cells.as_deref() else {
        let natural = table.widths.iter().sum::<usize>() + width - available;
        let current = rule_cell(start, offset, width, natural);
        let next = if right {
            (current + 1).min(width - 1)
        } else {
            current.saturating_sub(1)
        };
        return Some(rule_offset(start, next, width, natural));
    };
    let nonempty = || cells.iter().filter(|cell| !cell.text.is_empty());
    let target = if right {
        let next = document.next_grapheme(offset);
        nonempty()
            .find(|cell| next < cell.text.end)
            .map(|cell| next.max(cell.text.start))
    } else if offset > start {
        let previous = document.previous_grapheme(offset);
        nonempty()
            .rev()
            .find(|cell| previous >= cell.text.start)
            .map(|cell| {
                if previous < cell.text.end {
                    previous
                } else {
                    document.previous_grapheme(cell.text.end)
                }
            })
    } else {
        None
    };
    Some(target.unwrap_or(offset))
}

// Projected rules consist only of the three-byte glyphs ─ and ┼.
fn rule_cell(start: usize, offset: usize, width: usize, natural: usize) -> usize {
    let column = (offset - start) / '─'.len_utf8();
    ((column as u64 * width as u64 / natural as u64) as usize).min(width - 1)
}

fn rule_offset(start: usize, cell: usize, width: usize, natural: usize) -> usize {
    let column = (cell.min(width - 1) as u64 * natural as u64).div_ceil(width as u64);
    start + column as usize * '─'.len_utf8()
}

fn can_reflow(natural: &[usize], available: usize) -> bool {
    natural.iter().sum::<usize>() > available
        && natural.iter().map(|&width| width.min(8)).sum::<usize>() <= available
}

fn fit_columns(natural: &[usize], available: usize) -> Option<Vec<usize>> {
    if !can_reflow(natural, available) {
        return None;
    }
    // Very narrow panes retain horizontal scrolling instead of forcing prose
    // into unreadable one-grapheme columns. Short columns keep their width.
    let mut fitted: Vec<_> = natural.iter().map(|&width| width.min(8)).collect();
    let mut remaining = available.checked_sub(fitted.iter().sum())?;
    while remaining > 0 {
        // Give prose-heavy columns more room, without letting one extreme
        // cell consume the pane. Redistribute when a short column is full.
        let weight = |natural: usize| natural.min(available);
        let total: usize = fitted
            .iter()
            .zip(natural)
            .filter(|(width, natural)| width < natural)
            .map(|(_, &natural)| weight(natural))
            .sum();
        let budget = remaining;
        for (width, &natural) in fitted.iter_mut().zip(natural) {
            let share = (budget.saturating_mul(weight(natural)) / total).max(1);
            let add = (natural - *width).min(share).min(remaining);
            *width += add;
            remaining -= add;
        }
    }
    Some(fitted)
}
