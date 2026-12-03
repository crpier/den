//! Project pipe tables into aligned, selectable text with ordinary inline marks.
use super::{
    MAX_RENDERED_BYTES, Mark, MarkdownTable, MarkdownTableCell, MarkdownTableLine, Projection,
};
use crate::editing::columns::display_width;
use pulldown_cmark::Alignment;
use std::{io, ops::Range};

pub(super) struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Row>,
    parent: Option<Projection>,
}

struct Row {
    cells: Vec<Cell>,
    source: Option<Range<usize>>,
}

struct Cell {
    content: Projection,
    width: usize,
}

impl Table {
    pub(super) fn new(alignments: Vec<Alignment>) -> Self {
        Self {
            alignments,
            rows: Vec::new(),
            parent: None,
        }
    }

    pub(super) fn start_row(&mut self, source: Option<Range<usize>>) {
        self.rows.push(Row {
            cells: Vec::new(),
            source,
        });
    }

    pub(super) fn start_cell(&mut self, output: &mut Projection) {
        let style = if self.rows.len() == 1 {
            output.style | Mark::Strong as u8
        } else {
            output.style
        };
        self.parent = Some(std::mem::replace(
            output,
            Projection {
                style,
                ..Projection::default()
            },
        ));
    }

    pub(super) fn end_cell(&mut self, output: &mut Projection) {
        let parent = self
            .parent
            .take()
            .expect("a table cell has a parent projection");
        let mut content = std::mem::replace(output, parent);
        // Tabs would otherwise vary in width with the column's starting cell.
        // A one-byte replacement keeps style and link offsets intact.
        content.text = content.text.replace(['\n', '\t'], " ");
        let width = display_width(&content.text, 0);
        self.rows
            .last_mut()
            .expect("each table cell belongs to a row")
            .cells
            .push(Cell { content, width });
    }

    pub(super) fn finish(self, output: &mut Projection) -> io::Result<()> {
        let mut widths = vec![1; self.alignments.len()];
        for row in &self.rows {
            for (width, cell) in widths.iter_mut().zip(&row.cells) {
                *width = (*width).max(cell.width);
            }
        }
        let rail_count = widths.len().saturating_sub(1);
        let padding_and_text: usize = widths.iter().sum();
        let row_width = padding_and_text + rail_count * 3;
        // Bound padding before writing any rows. Unicode rails take three
        // bytes each; wide/combining cell text can exceed its display width.
        let extra_bytes: usize = self
            .rows
            .iter()
            .flat_map(|row| &row.cells)
            .map(|cell| cell.content.text.len().saturating_sub(cell.width))
            .sum();
        let projected_bytes = (row_width + rail_count * 2 + 1)
            .saturating_mul(self.rows.len())
            .saturating_add(row_width * 3 + 1)
            .saturating_add(extra_bytes);
        if projected_bytes > MAX_RENDERED_BYTES.saturating_sub(output.text.len()) {
            return Err(io::Error::other("Rendered Markdown exceeds 2 MiB"));
        }
        let start = output.text.len();
        let mut lines = Vec::with_capacity(self.rows.len() + 1);
        for (index, row) in self.rows.into_iter().enumerate() {
            let row_start = output.text.len();
            if let Some(source) = row.source {
                output.origins.push((source, row_start));
            }
            let mut cells = row.cells.into_iter();
            let mut positions = Vec::with_capacity(widths.len());
            for (column, (&width, alignment)) in widths.iter().zip(&self.alignments).enumerate() {
                if column != 0 {
                    output.text.push_str(" │ ");
                }
                let area_start = output.text.len();
                let cell = cells.next();
                let padding = width - cell.as_ref().map_or(0, |cell| cell.width);
                let left = match alignment {
                    Alignment::Right => padding,
                    Alignment::Center => padding / 2,
                    Alignment::Left | Alignment::None => 0,
                };
                output.text.extend(std::iter::repeat_n(' ', left));
                let text_start = output.text.len();
                if let Some(cell) = cell {
                    append_cell(output, cell.content);
                }
                positions.push(MarkdownTableCell {
                    area_start,
                    text: text_start..output.text.len(),
                });
                if column < rail_count {
                    output.text.extend(std::iter::repeat_n(' ', padding - left));
                }
            }
            output.text.push('\n');
            lines.push(MarkdownTableLine {
                start: row_start,
                cells: Some(positions),
            });
            if index == 0 {
                lines.push(MarkdownTableLine {
                    start: output.text.len(),
                    cells: None,
                });
                for (column, &width) in widths.iter().enumerate() {
                    if column != 0 {
                        output.text.push_str("─┼─");
                    }
                    output.text.extend(std::iter::repeat_n('─', width));
                }
                output.text.push('\n');
            }
        }
        output.tables.push(MarkdownTable {
            range: start..output.text.len(),
            widths,
            alignments: self.alignments,
            lines,
        });
        output.break_at(true);
        Ok(())
    }
}

fn append_cell(output: &mut Projection, cell: Projection) {
    let offset = output.text.len();
    output.text.push_str(&cell.text);
    output.spans.extend(
        cell.spans
            .into_iter()
            .map(|(range, style)| (offset + range.start..offset + range.end, style)),
    );
    output.links.extend(
        cell.links
            .into_iter()
            .map(|(range, target)| (offset + range.start..offset + range.end, target)),
    );
    output.images.extend(
        cell.images
            .into_iter()
            .map(|(range, target, kind)| (offset + range.start..offset + range.end, target, kind)),
    );
}
