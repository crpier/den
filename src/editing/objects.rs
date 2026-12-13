//! Text objects. All boundaries are document grapheme boundaries.
mod python;
pub(crate) mod rust;
mod small;
use crate::document::Document;
use std::{
    cell::Cell,
    ops::Range,
    time::{Duration, Instant},
};
use tree_sitter::{Language, ParseOptions, ParseState, Parser, Tree};
use unicode_segmentation::UnicodeSegmentation;

const LOOKAHEAD_LINES: usize = 10;
const MAX_BYTES: usize = 512 * 1024;
const BUDGET: Duration = Duration::from_millis(15);

enum Budget {
    Time(Instant),
    Work {
        parser_checks: Cell<usize>,
        walk_checks: Cell<usize>,
    },
}

impl Budget {
    fn new(bytes: usize) -> Self {
        // Tiny inputs have a small, bounded amount of work even if a cold or
        // preempted process takes longer than the interactive time budget.
        if bytes <= 1024 {
            Self::Work {
                parser_checks: Cell::new(64),
                walk_checks: Cell::new(4096),
            }
        } else {
            Self::Time(Instant::now() + BUDGET)
        }
    }

    fn parser_exhausted(&self) -> bool {
        match self {
            Self::Time(deadline) => Instant::now() >= *deadline,
            Self::Work { parser_checks, .. } => Self::spend(parser_checks),
        }
    }

    fn exhausted(&self) -> bool {
        match self {
            Self::Time(deadline) => Instant::now() >= *deadline,
            Self::Work { walk_checks, .. } => Self::spend(walk_checks),
        }
    }

    fn spend(left: &Cell<usize>) -> bool {
        let Some(next) = left.get().checked_sub(1) else {
            return true;
        };
        left.set(next);
        false
    }
}

fn parse(text: &str, language: Language, budget: &Budget) -> Option<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .expect("compatible bundled grammar");
    let mut expired = |_: &ParseState| budget.parser_exhausted();
    parser.parse_with_options(
        &mut |offset, _| &text.as_bytes()[offset..],
        None,
        Some(ParseOptions::new().progress_callback(&mut expired)),
    )
}

fn checked_range(
    doc: &Document,
    range: Range<usize>,
    linewise: bool,
    budget: &Budget,
) -> Option<(Range<usize>, bool)> {
    let text = doc.snapshot();
    (!budget.exhausted()
        && text.is_grapheme_boundary(range.start)
        && text.is_grapheme_boundary(range.end))
    .then_some((range, linewise))
}

fn whole_node(doc: &Document, text: &str, range: Range<usize>) -> (Range<usize>, bool) {
    let lines = doc.lines_touched(range.clone());
    let line_start = doc.line_start(*lines.start());
    let line_end = doc.line_end(*lines.end());
    if text[line_start..range.start].trim().is_empty()
        && (range.end >= line_end || text[range.end..line_end].trim().is_empty())
    {
        (line_start..doc.line_start(*lines.end() + 1), true)
    } else {
        (range, false)
    }
}

#[cfg(test)]
mod pair_tests {
    use super::*;

    #[test]
    fn tiny_syntax_budgets_cap_parsing_and_walks_independently() {
        let budget = Budget::new(1024);
        assert!((0..64).all(|_| !budget.parser_exhausted()));
        assert!(budget.parser_exhausted());
        assert!((0..4096).all(|_| !budget.exhausted()));
        assert!(budget.exhausted());
        assert!(matches!(Budget::new(1025), Budget::Time(_)));
    }

    #[test]
    fn local_pair_search_matches_forward_balancing_for_all_short_inputs() {
        for mut code in 0..3usize.pow(6) {
            let text: String = (0..6)
                .map(|_| {
                    let ch = ['(', ')', 'x'][code % 3];
                    code /= 3;
                    ch
                })
                .collect();
            let doc = Document::from_text(&text);
            let mut stack = Vec::new();
            let mut pairs = Vec::new();
            for (index, ch) in text.char_indices() {
                if ch == '(' {
                    stack.push(index);
                }
                if ch == ')'
                    && let Some(left) = stack.pop()
                {
                    pairs.push((left, index));
                }
            }
            for at in 0..=text.len() {
                for count in 1..=3 {
                    let expected = pairs
                        .iter()
                        .copied()
                        .filter(|&(left, right)| left <= at && at <= right)
                        .nth(count - 1);
                    assert_eq!(
                        pair_at(&doc, at, b'(', b')', count, None),
                        expected,
                        "{text} at {at}, count {count}"
                    );
                }
                for limit in at..=text.len() {
                    let expected = pairs
                        .iter()
                        .copied()
                        .find(|&(left, right)| left <= at && at <= right)
                        .or_else(|| {
                            pairs
                                .iter()
                                .copied()
                                .filter(|&(left, _)| at < left && left <= limit)
                                .min()
                        });
                    assert_eq!(
                        pair_at(&doc, at, b'(', b')', 1, Some(limit)),
                        expected,
                        "{text} at {at}, limit {limit}"
                    );
                }
            }
        }
    }
}

fn last_search_line(doc: &Document, at: usize) -> usize {
    (doc.line_of(at) + LOOKAHEAD_LINES).min(doc.line_count() - 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    GitHunk,
    Word,
    BigWord,
    Pair(char, char),
    Quote(char),
    Paragraph,
    Function,
    Parameter,
    Class,
    Docstring,
    IdentifierPart,
    Line,
    NearEnd,
    RestOfParagraph,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextObject {
    pub kind: ObjectKind,
    pub around: bool,
}

/// A pair enclosing the caret is formed by the unmatched opener to its left
/// and the unmatched closer to its right at the same depth. Prefer the shorter
/// side first to avoid a long scan when a local lookahead has no enclosing pair.
fn pair_at(
    doc: &Document,
    at: usize,
    open: u8,
    close: u8,
    count: usize,
    limit: Option<usize>,
) -> Option<(usize, usize)> {
    let text = doc.snapshot();
    let len = text.byte_len();
    if count == 0 || !text.is_char_boundary(at) {
        return None;
    }
    let after = at + usize::from(at < len && text.byte(at) == open);
    let left = || {
        let bytes = text.byte_slice(..after);
        let candidates = bytes
            .chunks()
            .rev()
            .flat_map(|chunk| chunk.bytes().rev())
            .enumerate()
            .map(|(offset, byte)| (after - 1 - offset, byte));
        unmatched_delimiter(&text, candidates, open, close, count)
    };
    let right = || {
        let bytes = text.byte_slice(after..);
        let candidates = bytes
            .chunks()
            .flat_map(str::bytes)
            .enumerate()
            .map(|(offset, byte)| (after + offset, byte));
        unmatched_delimiter(&text, candidates, close, open, count)
    };
    let enclosing = if at <= len - at {
        left().and_then(|left| Some((left, right()?)))
    } else {
        right().and_then(|right| Some((left()?, right)))
    };
    if enclosing.is_some() {
        return enclosing;
    }

    let limit = limit?;
    let bytes = text.byte_slice(after..);
    let mut openers = Vec::new();
    let mut depth_after_limit = 0;
    let mut ahead = None;
    for (offset, byte) in bytes.chunks().flat_map(str::bytes).enumerate() {
        let index = after + offset;
        if openers.is_empty() && (index > limit || ahead.is_some()) {
            break;
        }
        if index > at && (byte == open || byte == close) && text.is_grapheme_boundary(index) {
            if byte == open {
                if index <= limit {
                    openers.push(index);
                } else {
                    depth_after_limit += 1;
                }
            } else if depth_after_limit > 0 {
                depth_after_limit -= 1;
            } else if let Some(left) = openers.pop() {
                // Keep the earliest complete pair, even if an outer opener is unmatched.
                if ahead.is_none_or(|(earlier, _)| left < earlier) {
                    ahead = Some((left, index));
                }
            }
        }
    }
    ahead
}

fn unmatched_delimiter(
    text: &crop::Rope,
    candidates: impl Iterator<Item = (usize, u8)>,
    wanted: u8,
    nested: u8,
    mut count: usize,
) -> Option<usize> {
    let mut depth = 0;
    for (index, byte) in candidates {
        if (byte != wanted && byte != nested) || !text.is_grapheme_boundary(index) {
            continue;
        }
        if byte == nested {
            depth += 1;
        } else if depth > 0 {
            depth -= 1;
        } else {
            count -= 1;
            if count == 0 {
                return Some(index);
            }
        }
    }
    None
}

impl TextObject {
    pub(crate) fn parse(c: char, around: bool) -> Option<Self> {
        Some(Self {
            around,
            kind: match c {
                'h' if !around => ObjectKind::GitHunk,
                'w' => ObjectKind::Word,
                'W' => ObjectKind::BigWord,
                'b' | '(' | ')' => ObjectKind::Pair('(', ')'),
                '[' | ']' => ObjectKind::Pair('[', ']'),
                'B' | '{' | '}' => ObjectKind::Pair('{', '}'),
                '<' | '>' => ObjectKind::Pair('<', '>'),
                '\'' | '"' | '`' => ObjectKind::Quote(c),
                'p' => ObjectKind::Paragraph,
                'f' => ObjectKind::Function,
                'a' => ObjectKind::Parameter,
                'c' => ObjectKind::Class,
                'y' => ObjectKind::Docstring,
                's' => ObjectKind::IdentifierPart,
                '_' => ObjectKind::Line,
                _ => return None,
            },
        })
    }

    pub(crate) fn range(
        self,
        doc: &Document,
        at: usize,
        count: usize,
    ) -> Option<(Range<usize>, bool)> {
        self.resolve(doc, at, count, true)
    }

    pub(crate) fn range_local(self, doc: &Document, at: usize) -> Option<(Range<usize>, bool)> {
        self.resolve(doc, at, 1, false)
    }

    fn resolve(
        self,
        doc: &Document,
        at: usize,
        count: usize,
        seek: bool,
    ) -> Option<(Range<usize>, bool)> {
        let line = doc.line_of(at);
        let last_line = if seek {
            last_search_line(doc, at)
        } else {
            line
        };
        let range = match self.kind {
            ObjectKind::GitHunk => return None, // Resolved against the workspace's live Git snapshot.
            ObjectKind::Word | ObjectKind::BigWord => self.word(doc, at, count, seek, last_line)?,
            ObjectKind::Function | ObjectKind::Class | ObjectKind::Docstring => {
                return if count != 1 {
                    None
                } else if self.kind == ObjectKind::Function
                    && doc
                        .path()
                        .and_then(|p| p.extension())
                        .is_some_and(|ext| ext == "rs")
                {
                    rust::function(doc, at, self.around)
                } else {
                    python::object(doc, at, self, last_line)
                };
            }
            ObjectKind::IdentifierPart
            | ObjectKind::Line
            | ObjectKind::NearEnd
            | ObjectKind::RestOfParagraph => {
                return small::object(doc, at, self, count);
            }
            ObjectKind::Parameter => {
                return (count == 1)
                    .then(|| rust::parameter(doc, at, self.around, last_line))
                    .flatten();
            }
            ObjectKind::Pair(open, close) => {
                let limit = (seek && count == 1).then(|| doc.line_end(last_line));
                let (left, right) = pair_at(doc, at, open as u8, close as u8, count, limit)?;
                if self.around {
                    left..doc.next_grapheme(right)
                } else {
                    doc.next_grapheme(left)..right
                }
            }
            ObjectKind::Quote(quote) => {
                if count != 1 {
                    return None;
                }
                for row in line..=last_line {
                    let start = doc.line_start(row);
                    let mut escaped = false;
                    let mut open = None;
                    for (index, grapheme) in doc.line(row).grapheme_indices(true) {
                        let offset = start + index;
                        let end = offset + grapheme.len();
                        if !escaped && grapheme.starts_with(quote) {
                            if let Some((left, inner)) = open.take() {
                                if at <= offset && (seek || left <= at) {
                                    let range = if self.around {
                                        left..end
                                    } else {
                                        inner..offset
                                    };
                                    return Some((range, false));
                                }
                            } else {
                                open = Some((offset, end));
                            }
                        }
                        escaped = !escaped && grapheme == "\\";
                    }
                }
                return None;
            }
            ObjectKind::Paragraph => {
                let blank = |line| doc.line(line).trim().is_empty();
                let last = doc.line_count() - 1;
                let start_line = if seek && blank(line) {
                    (line + 1..=last_line).find(|&row| !blank(row))?
                } else {
                    line
                };
                let on_blank = blank(start_line);
                let mut start = start_line;
                let mut end = start_line;
                while start > 0 && blank(start - 1) == on_blank {
                    start -= 1;
                }
                while end < last && blank(end + 1) == on_blank {
                    end += 1;
                }
                for _ in 1..count {
                    while end < last && blank(end + 1) {
                        end += 1;
                    }
                    if end == last {
                        break;
                    }
                    end += 1;
                    while end < last && !blank(end + 1) {
                        end += 1;
                    }
                }
                if self.around {
                    if end < last && blank(end + 1) {
                        while end < last && blank(end + 1) {
                            end += 1;
                        }
                    } else if start_line == line {
                        while start > 0 && blank(start - 1) {
                            start -= 1;
                        }
                    }
                }
                return Some((doc.line_start(start)..doc.line_start(end + 1), true));
            }
        };
        Some((range, false))
    }

    fn word(
        self,
        doc: &Document,
        at: usize,
        count: usize,
        seek: bool,
        last_line: usize,
    ) -> Option<Range<usize>> {
        let class = |at| {
            let kind = super::motions::class(doc, at);
            if self.kind == ObjectKind::BigWord && kind != 0 {
                1
            } else {
                kind
            }
        };
        let origin = at;
        let mut at = at;
        if seek {
            let limit = doc.line_end(last_line);
            while at < limit && class(at) == 0 {
                at = doc.next_grapheme(at);
            }
            if at >= limit {
                return None;
            }
        }
        let line = doc.line_of(at);
        let line_start = doc.line_start(line);
        let line_end = doc.line_end(line);
        if at >= line_end {
            return None;
        }
        let mut start = at;
        let kind = class(at);
        while start > line_start {
            let prev = doc.previous_grapheme(start);
            if class(prev) != kind {
                break;
            }
            start = prev;
        }
        let mut end = at;
        while end < line_end && class(end) == kind {
            end = doc.next_grapheme(end);
        }
        for _ in 0..(count - 1 + usize::from(self.around && kind == 0)) {
            while end < doc.len() && class(end) == 0 {
                end = doc.next_grapheme(end);
            }
            if end == doc.len() {
                break;
            }
            let next_kind = class(end);
            while end < doc.len() && class(end) == next_kind {
                end = doc.next_grapheme(end);
            }
        }
        if self.around && kind != 0 {
            let next_line_end = doc.line_end(doc.line_of(end));
            let before = end;
            while end < next_line_end && class(end) == 0 {
                end = doc.next_grapheme(end);
            }
            if end == before && at == origin {
                while start > line_start {
                    let prev = doc.previous_grapheme(start);
                    if class(prev) != 0 {
                        break;
                    }
                    start = prev;
                }
            }
        }
        Some(start..end)
    }
}
