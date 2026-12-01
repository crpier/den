//! A small compatibility layer for Pandoc blocks that otherwise collapse
//! into prose. The surrounding document is still parsed by pulldown-cmark.
use std::io;

use pulldown_cmark::Alignment;

use super::{Mark, Projection, table::Table};

pub(super) enum Block<'a> {
    Table(Vec<Vec<String>>),
    Lines(Vec<&'a str>),
    Definitions(Vec<(&'a str, &'a str)>),
}

impl<'a> Block<'a> {
    pub(super) fn read(source: &'a str) -> Option<(Self, usize)> {
        let mut lines = Lines { rest: source };
        let first = lines.next()?;
        let (block, end) = if let Some(first) = line_block_row(first) {
            let mut rows = vec![first];
            while let Some(line) = line_block_row(lines.peek().unwrap_or_default()) {
                lines.next();
                rows.push(line);
            }
            (rows.len() > 1).then_some((Self::Lines(rows), lines))?
        } else if let Some(definitions) = compact_definitions(first, &mut lines) {
            (Self::Definitions(definitions), lines)
        } else if let Some(columns) = divider(first) {
            let header = cells(lines.next()?, &columns)?;
            if divider(lines.next()?)? != columns {
                return None;
            }
            let rows = multiline(header, &columns, &mut lines)?;
            (Self::Table(rows), lines)
        } else {
            let columns = divider(lines.next()?)?;
            let mut rows = vec![cells(first, &columns)?];
            while let Some(line) = lines.peek().filter(|line| !line.trim().is_empty()) {
                rows.push(cells(line, &columns)?);
                lines.next();
            }
            (rows.len() > 1).then_some((Self::Table(rows), lines))?
        };
        // Don't consume a prefix of a normal paragraph or adjacent markup.
        if end.peek().is_some_and(|line| !line.trim().is_empty()) {
            return None;
        }
        Some((block, source.len() - end.rest.len()))
    }

    pub(super) fn write(self, output: &mut Projection) -> io::Result<()> {
        output.break_at(true);
        match self {
            Self::Table(rows) => {
                let mut table = Table::new(vec![Alignment::Left; rows[0].len()]);
                for row in rows {
                    table.start_row();
                    for value in row {
                        table.start_cell(output);
                        output.write(&value);
                        table.end_cell(output);
                    }
                }
                table.finish(output)
            }
            Self::Definitions(definitions) => {
                let style = output.style;
                for (term, definition) in definitions {
                    output.style |= Mark::Strong as u8;
                    output.write(term);
                    output.style = style;
                    output.break_at(false);
                    output.write("  ");
                    output.write(definition);
                    output.break_at(false);
                }
                output.break_at(true);
                Ok(())
            }
            Self::Lines(lines) => {
                let start = output.text.len();
                for line in lines {
                    output.write(line);
                    output.write("\n");
                }
                output.verbatim.push(start..output.text.len());
                output.break_at(true);
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Lines<'a> {
    rest: &'a str,
}

impl<'a> Lines<'a> {
    fn peek(mut self) -> Option<&'a str> {
        self.next()
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
        self.rest = rest;
        Some(line.strip_suffix('\r').unwrap_or(line))
    }
}

fn compact_definitions<'a>(
    first: &'a str,
    lines: &mut Lines<'a>,
) -> Option<Vec<(&'a str, &'a str)>> {
    // pulldown-cmark accepts blank-separated terms. In the compact Pandoc
    // spelling it instead treats each next term as lazy continuation text.
    let mut scan = *lines;
    let mut term = first;
    let mut definitions = Vec::new();
    loop {
        if term.trim().is_empty() || term.starts_with(char::is_whitespace) {
            return None;
        }
        let definition = scan.next()?.strip_prefix("  : ")?;
        if definition.trim().is_empty() {
            return None;
        }
        definitions.push((term, definition));
        match scan.peek() {
            Some(line) if !line.trim().is_empty() => term = scan.next()?,
            _ => break,
        }
    }
    if definitions.len() < 2 {
        return None;
    }
    *lines = scan;
    Some(definitions)
}

fn line_block_row(line: &str) -> Option<&str> {
    let text = line.strip_prefix("| ")?;
    (!text.contains('|')).then_some(text)
}

fn divider(line: &str) -> Option<Vec<usize>> {
    if !line.starts_with('-') || !line.bytes().all(|b| matches!(b, b'-' | b' ')) {
        return None;
    }
    let starts: Vec<_> = line
        .match_indices('-')
        .filter_map(|(at, _)| (at == 0 || line.as_bytes()[at - 1] == b' ').then_some(at))
        .collect();
    ((2..=64).contains(&starts.len()) && line.split_ascii_whitespace().all(|run| run.len() >= 3))
        .then_some(starts)
}

fn cells(line: &str, columns: &[usize]) -> Option<Vec<String>> {
    let cells = fragments(line, columns)?;
    (!cells.iter().any(String::is_empty)).then_some(cells)
}

fn fragments(line: &str, columns: &[usize]) -> Option<Vec<String>> {
    // These are fixed-width source tables, not markup with pipe separators.
    // Slice by terminal cells so a wide glyph doesn't shift a later column.
    use unicode_segmentation::UnicodeSegmentation;
    let mut fragments = vec![String::new(); columns.len()];
    let mut cell = 0;
    let mut index = 0;
    for grapheme in line.graphemes(true) {
        if let Some(&next) = columns.get(index + 1)
            && cell >= next
        {
            // Avoid treating prose around a spaced thematic break as a
            // table just because the lines happen to be long enough.
            if cell != next || !fragments[index].ends_with("  ") {
                return None;
            }
            index += 1;
        }
        let width = crate::editing::columns::cell_width(grapheme, cell);
        if columns
            .get(index + 1)
            .is_some_and(|next| cell + width > *next)
        {
            return None;
        }
        fragments[index].push_str(grapheme);
        cell += width;
    }
    Some(
        fragments
            .into_iter()
            .map(|value| value.trim().to_owned())
            .collect(),
    )
}

fn multiline(
    header: Vec<String>,
    columns: &[usize],
    lines: &mut Lines<'_>,
) -> Option<Vec<Vec<String>>> {
    let mut rows = vec![header];
    let mut row: Option<Vec<String>> = None;
    for line in lines.take(4096) {
        if divider(line).as_deref() == Some(columns) {
            rows.extend(row);
            return (rows.len() > 1).then_some(rows);
        }
        if line.trim().is_empty() {
            rows.extend(row.take());
        } else if let Some(row) = &mut row {
            for (cell, continuation) in row.iter_mut().zip(fragments(line, columns)?) {
                if !continuation.is_empty() {
                    cell.push(' ');
                    cell.push_str(&continuation);
                }
            }
        } else {
            row = Some(cells(line, columns)?);
        }
    }
    None
}
