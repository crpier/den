//! Grapheme-safe motions shared by navigation and operators.
use super::Motion;
use crate::document::Document;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn class(document: &Document, at: usize) -> u8 {
    let end = document.next_grapheme(at);
    grapheme_class(&document.slice(at..end))
}

fn grapheme_class(text: &str) -> u8 {
    let Some(c) = text.chars().next() else {
        return 0;
    };
    character_class(c)
}

fn character_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn word_class(document: &Document, at: usize, big: bool) -> u8 {
    let kind = class(document, at);
    if big && kind != 0 { 1 } else { kind }
}

/// Unlike `e`, a one-grapheme remainder still belongs to the current word.
pub fn change_word_end(document: &Document, mut at: usize, count: usize, big: bool) -> usize {
    let class = |at| word_class(document, at, big);
    let kind = class(at);
    if kind == 0 {
        if count == 1 && is_empty_line(document, at) {
            // An empty line is already one word stop; change inserts there.
            return at;
        }
        return word_target(
            document,
            at,
            if big {
                Motion::BigWordForward
            } else {
                Motion::WordForward
            },
            count,
        );
    }
    loop {
        let next = document.next_grapheme(at);
        if next == document.len() || class(next) != kind {
            break;
        }
        at = next;
    }
    if count > 1 {
        at = word_target(
            document,
            at,
            if big {
                Motion::BigWordEnd
            } else {
                Motion::WordEnd
            },
            count - 1,
        );
    }
    document.next_grapheme(at)
}

/// Skip whitespace to the left, then consume one word without crossing `floor`.
pub(crate) fn word_backward(document: &Document, at: usize, floor: usize, big: bool) -> usize {
    if at <= floor {
        return at;
    }
    // Insert word deletion stays within its physical line. For pure ASCII no
    // grapheme boundary or CRLF can occur inside this line prefix.
    let rope = document.snapshot();
    let prefix = rope.byte_slice(floor..at);
    if prefix.chunks().all(str::is_ascii) {
        let mut kind = 0;
        let consumed = prefix
            .chunks()
            .rev()
            .flat_map(|chunk| chunk.bytes().rev())
            .take_while(|&byte| {
                let next_kind = character_class(char::from(byte));
                let next_kind = if big && next_kind != 0 { 1 } else { next_kind };
                if kind != 0 && kind != next_kind {
                    return false;
                }
                kind = next_kind;
                true
            })
            .count();
        return at - consumed;
    }
    backward_word(document, at, floor, big, false)
}

fn backward_word(
    document: &Document,
    mut at: usize,
    floor: usize,
    big: bool,
    stop_on_empty: bool,
) -> usize {
    let mut kind = 0;
    while at > floor {
        let previous = document.previous_grapheme(at);
        if previous < floor {
            break;
        }
        let next_kind = word_class(document, previous, big);
        if kind != 0 && kind != next_kind {
            break;
        }
        at = previous;
        kind = next_kind;
        if stop_on_empty && kind == 0 && is_empty_line(document, at) {
            break;
        }
    }
    at
}

fn is_empty_line(document: &Document, at: usize) -> bool {
    let row = document.line_of(at);
    document.line_start(row) == document.line_end(row)
}

pub(crate) fn forward_words(
    document: &Document,
    mut at: usize,
    count: usize,
    big: bool,
    operator: bool,
) -> usize {
    let class = |at| word_class(document, at, big);
    for step in 0..count {
        let before = at;
        let last_step = operator && step + 1 == count;
        let limit = if last_step {
            let row = document.line_of(at);
            if at < document.line_end(row) {
                document.line_end(row)
            } else {
                // At an empty line, the line break itself is the next unit.
                document.line_start(row + 1)
            }
        } else {
            document.len()
        };
        let kind = class(at);
        if kind == 0 && at < limit {
            at = document.next_grapheme(at);
        } else if kind != 0 {
            while at < limit && class(at) == kind {
                at = document.next_grapheme(at);
            }
        }
        while at < limit && class(at) == 0 && !is_empty_line(document, at) {
            at = document.next_grapheme(at);
        }
        if at == before {
            break;
        }
    }
    at
}

pub fn word_target(document: &Document, mut at: usize, motion: Motion, count: usize) -> usize {
    let big = matches!(
        motion,
        Motion::BigWordForward | Motion::BigWordBackward | Motion::BigWordEnd
    );
    if matches!(motion, Motion::WordForward | Motion::BigWordForward) {
        return forward_words(document, at, count, big, false);
    }
    let class = |at| word_class(document, at, big);
    for _ in 0..count {
        let before = at;
        match motion {
            Motion::WordBackward | Motion::BigWordBackward => {
                at = backward_word(document, at, 0, big, true);
            }
            Motion::WordEnd | Motion::BigWordEnd => {
                let next = document.next_grapheme(at);
                if next < document.len() {
                    at = next;
                }
                while at < document.len() && class(at) == 0 {
                    at = document.next_grapheme(at);
                }
                let kind = class(at);
                while at < document.len() {
                    let next = document.next_grapheme(at);
                    if next == document.len() || class(next) != kind {
                        break;
                    }
                    at = next;
                }
            }
            _ => unreachable!("not a word motion"),
        }
        if at == before {
            break;
        }
    }
    at
}

pub(crate) fn previous_word_end(
    document: &Document,
    mut at: usize,
    count: usize,
    big: bool,
) -> usize {
    for _ in 0..count {
        if at == 0 {
            break;
        }
        let kind = word_class(document, at, big);
        at = document.previous_grapheme(at);
        while at > 0 && kind != 0 && word_class(document, at, big) == kind {
            at = document.previous_grapheme(at);
        }
        while at > 0 && word_class(document, at, big) == 0 {
            let line = document.line_of(at);
            if document.line_start(line) == document.line_end(line) {
                break; // An empty line counts as a word stop.
            }
            at = document.previous_grapheme(at);
        }
    }
    at
}

/// Prefer a keyword at or after the cursor, then a nonblank punctuation run.
pub(crate) fn word_on_line(
    document: &Document,
    cursor: usize,
) -> Option<(std::ops::Range<usize>, bool)> {
    let line = document.line_of(cursor);
    let start = document.line_start(line);
    let text = document.line(line);
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let kind = |byte: u8| character_class(char::from(byte));
        let mut at = cursor - start;
        let mut punctuation = None;
        while let Some(&byte) = bytes.get(at) {
            let class = kind(byte);
            let end = at
                + bytes[at..]
                    .iter()
                    .take_while(|&&byte| kind(byte) == class)
                    .count();
            if class == 1 || (class == 2 && punctuation.is_none()) {
                let first = at
                    - bytes[..at]
                        .iter()
                        .rev()
                        .take_while(|&&byte| kind(byte) == class)
                        .count();
                let range = start + first..start + end;
                if class == 1 {
                    return Some((range, true));
                }
                punctuation = Some((range, false));
            }
            at = end;
        }
        return punctuation;
    }
    let mut graphemes = text.grapheme_indices(true).peekable();
    let mut punctuation = None;
    while let Some((at, grapheme)) = graphemes.next() {
        let kind = grapheme_class(grapheme);
        while graphemes
            .peek()
            .is_some_and(|(_, next)| grapheme_class(next) == kind)
        {
            graphemes.next();
        }
        let end = graphemes.peek().map_or(text.len(), |(at, _)| *at);
        let range = start + at..start + end;
        if range.end > cursor {
            if kind == 1 {
                return Some((range, true));
            }
            if kind == 2 && punctuation.is_none() {
                punctuation = Some((range, false));
            }
        }
    }
    punctuation
}

fn bracket(byte: u8) -> Option<(u8, bool)> {
    Some(match byte {
        b'(' => (b')', false),
        b')' => (b'(', true),
        b'[' => (b']', false),
        b']' => (b'[', true),
        b'{' => (b'}', false),
        b'}' => (b'{', true),
        _ => return None,
    })
}

/// Textual bracket matching, starting at the first bracket at or after the cursor on its line.
pub(crate) fn matching_bracket(document: &Document, cursor: usize) -> Option<usize> {
    let end = document.line_end(document.line_of(cursor));
    let text = document.snapshot();
    let start = cursor
        + text
            .byte_slice(cursor..end)
            .chunks()
            .flat_map(str::bytes)
            .position(|byte| bracket(byte).is_some())?;
    scan_bracket(&text, start, 0..text.byte_len())
}

/// Match under the cursor (or just before it in Insert) without searching beyond
/// visible lines or scanning an arbitrarily long line on every redraw.
pub(crate) fn visible_bracket_pair(
    document: &Document,
    cursor: usize,
    lines: std::ops::Range<usize>,
    insert: bool,
) -> Option<[usize; 2]> {
    const MAX_SCAN: usize = 64 * 1024;
    let line = document.line_of(cursor);
    if !lines.contains(&line) {
        return None;
    }
    let text = document.snapshot();
    let mut start = cursor;
    if cursor == text.byte_len() || bracket(text.byte(cursor)).is_none() {
        if !insert || cursor == document.line_start(line) {
            return None;
        }
        start = document.previous_grapheme(cursor);
    }
    let mut lower = document
        .line_start(lines.start)
        .max(start.saturating_sub(MAX_SCAN));
    let mut upper = document
        .line_start(lines.end)
        .min(start.saturating_add(MAX_SCAN));
    while !text.is_char_boundary(lower) {
        lower += 1;
    }
    while !text.is_char_boundary(upper) {
        upper -= 1;
    }
    Some([start, scan_bracket(&text, start, lower..upper)?])
}

fn scan_bracket(text: &crop::Rope, start: usize, bounds: std::ops::Range<usize>) -> Option<usize> {
    let origin = text.byte(start);
    let (partner, backwards) = bracket(origin)?;
    let mut depth = 1;
    let mut visit = |byte| {
        if byte == origin {
            depth += 1;
        }
        if byte == partner {
            depth -= 1;
        }
        depth == 0
    };
    let at = if backwards {
        let distance = text
            .byte_slice(bounds.start..start)
            .chunks()
            .rev()
            .flat_map(|chunk| chunk.bytes().rev())
            .position(&mut visit)?;
        start - distance - 1
    } else {
        let distance = text
            .byte_slice(start + 1..bounds.end)
            .chunks()
            .flat_map(str::bytes)
            .position(&mut visit)?;
        start + 1 + distance
    };
    let mut at = at;
    while !text.is_grapheme_boundary(at) {
        at -= 1;
    }
    Some(at)
}

pub(crate) fn last_nonblank(document: &Document, line: usize) -> usize {
    if document.annotation_on_line(line).is_some() {
        return document.line_start(line);
    }
    let text = document.line(line);
    document.line_start(line)
        + text
            .grapheme_indices(true)
            .rfind(|(_, g)| !matches!(*g, " " | "\t"))
            .map_or(0, |(at, _)| at)
}

pub fn first_nonblank(document: &Document, line: usize) -> usize {
    if document.annotation_on_line(line).is_some() {
        return document.line_start(line);
    }
    let text = document.line(line);
    let leading = text.len() - text.trim_start_matches([' ', '\t']).len();
    // A leading space with combining marks is one grapheme.
    document.line_start(line)
        + text
            .grapheme_indices(true)
            .find(|(at, g)| *at + g.len() > leading)
            .map_or(text.len(), |(at, _)| at)
}

/// The first empty line after crossing text, or the document edge on the last step.
/// Return the cursor destination and whether the motion includes its final grapheme.
pub fn paragraph_target(
    document: &Document,
    at: usize,
    backward: bool,
    count: usize,
) -> Option<(usize, bool)> {
    let last = document.line_count() - 1;
    let mut line = document.line_of(at);
    let is_empty = |line| document.line_start(line) == document.line_end(line);
    for step in 1..=count {
        let mut crossed_text = !is_empty(line);
        loop {
            let edge = if backward { line == 0 } else { line == last };
            if edge {
                // Like Neovim, fail the entire motion if more steps remain.
                if step < count {
                    return None;
                }
                break;
            }
            line = if backward { line - 1 } else { line + 1 };
            if is_empty(line) {
                if crossed_text {
                    break;
                }
            } else {
                crossed_text = true;
            }
        }
    }
    if !backward && line == last && !is_empty(line) {
        Some((document.previous_grapheme(document.line_end(line)), true))
    } else {
        Some((document.line_start(line), false))
    }
}

pub fn find_target(document: &Document, at: usize, motion: Motion, count: usize) -> Option<usize> {
    let Motion::Find {
        needle,
        backward,
        till,
        skip_adjacent,
    } = motion
    else {
        return None;
    };
    let line = document.line_of(at);
    if document.annotation_on_line(line).is_some() {
        return None;
    }
    let start = document.line_start(line);
    let text = document.line(line);
    let index = at - start;
    let adjacent = if backward {
        document.previous_grapheme(at)
    } else {
        document.next_grapheme(at)
    };
    let accepts =
        |offset, g: &str| g.starts_with(needle) && (!skip_adjacent || start + offset != adjacent);
    let graphemes = text.grapheme_indices(true);
    let found = if backward {
        graphemes
            .rev()
            .filter(|&(offset, g)| offset < index && accepts(offset, g))
            .nth(count.saturating_sub(1))
    } else {
        graphemes
            .filter(|&(offset, g)| offset > index && accepts(offset, g))
            .nth(count.saturating_sub(1))
    }?;
    let offset = start + found.0;
    Some(if !till {
        offset
    } else if backward {
        document.next_grapheme(offset)
    } else {
        document.previous_grapheme(offset)
    })
}

#[cfg(test)]
mod bracket_tests {
    use super::*;

    #[test]
    fn visible_matching_is_bounded_but_percent_can_cross_the_whole_document() {
        let source = format!("[{}]", "界".repeat(24_000));
        let document = Document::from_text(&source);
        let end = source.len() - 1;
        assert_eq!(visible_bracket_pair(&document, 0, 0..1, false), None);
        assert_eq!(visible_bracket_pair(&document, end, 0..1, false), None);
        assert_eq!(matching_bracket(&document, 0), Some(end));
        assert_eq!(matching_bracket(&document, end), Some(0));
    }
}
