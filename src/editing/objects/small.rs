use super::{ObjectKind, TextObject};
use crate::document::Document;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn object(
    doc: &Document,
    at: usize,
    object: TextObject,
    count: usize,
) -> Option<(Range<usize>, bool)> {
    let row = doc.line_of(at);
    let base = doc.line_start(row);
    let line = doc.line(row);
    let range = match object.kind {
        ObjectKind::Line if count == 1 => {
            let text = if object.around {
                line.as_str()
            } else {
                line.trim_start()
            };
            doc.line_end(row) - text.len()..doc.line_end(row)
        }
        ObjectKind::NearEnd => {
            let (end, _) = line
                .trim_end()
                .grapheme_indices(true)
                .rev()
                .nth(count.checked_sub(1)?)?;
            at..base + end
        }
        ObjectKind::RestOfParagraph => {
            if line.trim().is_empty() {
                return None;
            }
            let mut remaining = count;
            let mut end = row + 1;
            while end < doc.line_count() {
                if doc.line(end).trim().is_empty() {
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                    while end < doc.line_count() && doc.line(end).trim().is_empty() {
                        end += 1;
                    }
                } else {
                    end += 1;
                }
            }
            return Some((base..doc.line_start(end), true));
        }
        ObjectKind::IdentifierPart => {
            let range = identifier_part(&line, at - base, object.around, count)?;
            base + range.start..base + range.end
        }
        _ => return None,
    };
    (range.start < range.end
        && doc.snapshot().is_grapheme_boundary(range.start)
        && doc.snapshot().is_grapheme_boundary(range.end))
    .then_some((range, false))
}

fn identifier_part(line: &str, at: usize, around: bool, count: usize) -> Option<Range<usize>> {
    let word = |g: &str| g.starts_with(|ch: char| ch == '_' || ch.is_alphanumeric());
    let tail = line.get(at..)?;
    if !tail.graphemes(true).next().is_some_and(word) {
        return None;
    }
    let start = line[..at]
        .grapheme_indices(true)
        .rev()
        .take_while(|(_, g)| word(g))
        .last()
        .map_or(at, |(i, _)| i);
    let end = tail
        .grapheme_indices(true)
        .find(|(_, g)| !word(g))
        .map_or(line.len(), |(i, _)| at + i);
    let mut graphemes = line[start..end].grapheme_indices(true).peekable();
    let mut parts = Vec::new();
    let mut part = None;
    let mut prev: Option<char> = None;
    while let Some((relative, g)) = graphemes.next() {
        let offset = start + relative;
        let ch = g.chars().next()?;
        if ch == '_' {
            if let Some(begin) = part.take() {
                parts.push(begin..offset);
            }
            prev = None;
            continue;
        }
        let next = graphemes.peek().and_then(|(_, g)| g.chars().next());
        let split = prev.is_some_and(|p| {
            p.is_numeric() != ch.is_numeric()
                || ch.is_uppercase()
                    && (p.is_lowercase()
                        || p.is_uppercase() && next.is_some_and(char::is_lowercase))
        });
        if split && let Some(begin) = part.take() {
            parts.push(begin..offset);
        }
        part.get_or_insert(offset);
        prev = Some(ch);
    }
    if let Some(begin) = part {
        parts.push(begin..end);
    }
    let index = parts
        .iter()
        .position(|p| p.end > at)
        .or_else(|| parts.len().checked_sub(1))?;
    let last_index = index.checked_add(count.checked_sub(1)?)?;
    let mut result = parts[index].start..parts.get(last_index)?.end;
    if around {
        let after = parts.get(last_index + 1).map_or(end, |p| p.start);
        if result.end != after {
            result.end = after;
        } else {
            result.start = index.checked_sub(1).map_or(start, |i| parts[i].end);
        }
    }
    Some(result)
}
