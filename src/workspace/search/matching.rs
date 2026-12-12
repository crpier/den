//! Matching policy shared by local search and picker filtering.
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use std::{
    cmp::Reverse,
    collections::HashMap,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchMode {
    #[default]
    Exact,
    Fuzzy,
    Regex,
}

impl SearchMode {
    pub(crate) const COUNT: usize = 3;

    pub(crate) fn index(self) -> usize {
        self as usize
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Exact => Self::Fuzzy,
            Self::Fuzzy => Self::Regex,
            Self::Regex => Self::Exact,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Fuzzy => "Fuzzy",
            Self::Regex => "Regex",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::workspace) enum SearchCase {
    #[default]
    Default,
    Sensitive,
    Insensitive,
}

impl SearchCase {
    pub(in crate::workspace) fn insensitive(self, mode: SearchMode, text: &str) -> bool {
        match self {
            Self::Sensitive => false,
            Self::Insensitive => true,
            Self::Default => match mode {
                SearchMode::Exact => exact_literal(text, false).1,
                SearchMode::Fuzzy => !text.chars().any(char::is_uppercase),
                SearchMode::Regex => false,
            },
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Query {
    pub(super) mode: SearchMode,
    pub(super) text: Arc<str>,
    verbatim: bool,
    pub(super) case: SearchCase,
    pub(super) word: Option<Arc<str>>,
}

impl Query {
    pub(super) fn typed(mode: SearchMode, text: String) -> Self {
        Self {
            mode,
            text: text.into(),
            verbatim: false,
            case: SearchCase::Default,
            word: None,
        }
    }

    pub(super) fn selection(text: String) -> Self {
        Self {
            mode: SearchMode::Exact,
            text: text.into(),
            verbatim: true,
            case: SearchCase::Default,
            word: None,
        }
    }

    pub(super) fn substitute_pattern(&self) -> Result<(String, bool), String> {
        match self.mode {
            SearchMode::Exact => {
                let (literal, smart) = exact_literal(&self.text, self.verbatim);
                let insensitive = match self.case {
                    SearchCase::Default => smart,
                    SearchCase::Insensitive => true,
                    SearchCase::Sensitive => false,
                };
                Ok((literal_pattern(literal, false), insensitive))
            }
            SearchMode::Regex => Ok((self.text.to_string(), self.case == SearchCase::Insensitive)),
            SearchMode::Fuzzy => Err("Cannot substitute a Fuzzy search; enter a pattern".into()),
        }
    }

    pub(super) fn scan(&self, text: &str, canceled: &AtomicBool) -> Result<Hits, String> {
        match self.mode {
            SearchMode::Exact => {
                let (literal, smart) = exact_literal(&self.text, self.verbatim);
                let insensitive = match self.case {
                    SearchCase::Default => smart,
                    SearchCase::Insensitive => true,
                    SearchCase::Sensitive => false,
                };
                if literal.is_empty() {
                    return Ok(Hits::ordered(Vec::new()));
                }
                if !insensitive || (literal.is_ascii() && text.is_ascii()) {
                    return literal_hits(literal, text, insensitive, canceled);
                }
                let pattern = literal_pattern(literal, insensitive);
                super::pcre::match_ranges(&pattern, text, canceled).map(Hits::ordered)
            }
            SearchMode::Regex => super::pcre::regex_ranges(
                &self.text,
                text,
                canceled,
                self.case == SearchCase::Insensitive,
            )
            .map(Hits::ordered),
            SearchMode::Fuzzy => fuzzy_hits(
                &self.text,
                text,
                canceled,
                self.case.insensitive(self.mode, &self.text),
            ),
        }
    }
}

pub(crate) fn exact_literal(query: &str, verbatim: bool) -> (&str, bool) {
    // Escape only the reserved leading marker. Everything after it is literal.
    let escaped = !verbatim && query.starts_with(r"\\C");
    let forced = !verbatim && query.starts_with(r"\C");
    let text = if escaped {
        &query[1..]
    } else if forced {
        &query[2..]
    } else {
        query
    };
    (text, !forced && !text.chars().any(char::is_uppercase))
}

pub(crate) fn exact_pattern(query: &str, verbatim: bool) -> Option<String> {
    let (text, insensitive) = exact_literal(query, verbatim);
    if text.is_empty() {
        return None;
    }
    Some(literal_pattern(text, insensitive))
}

fn literal_pattern(text: &str, insensitive: bool) -> String {
    let mut pattern = String::new();
    if insensitive {
        pattern.push_str("(?i)");
    }
    for ch in text.chars() {
        if r"\.^$|?*+()[]{}".contains(ch) {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

const MAX_HITS: usize = 250_000;

fn literal_hits(
    literal: &str,
    text: &str,
    insensitive: bool,
    canceled: &AtomicBool,
) -> Result<Hits, String> {
    let deadline = Instant::now() + Duration::from_millis(750);
    let (folded, needle);
    let (text, literal) = if insensitive {
        folded = text.to_ascii_lowercase();
        needle = literal.to_ascii_lowercase();
        (folded.as_str(), needle.as_str())
    } else {
        (text, literal)
    };
    let mut hits = Vec::new();
    for (start, _) in text.match_indices(literal) {
        if hits.len() % 4096 == 0 && canceled.load(Ordering::Relaxed) {
            return Err("Search canceled".into());
        }
        if hits.len() == MAX_HITS {
            return Err("Search exceeded 250,000 matches".into());
        }
        hits.push(start..start + literal.len());
    }
    if canceled.load(Ordering::Relaxed) {
        return Err("Search canceled".into());
    }
    if Instant::now() >= deadline {
        return Err("Search exceeded time limit".into());
    }
    Ok(Hits::ordered(hits))
}

pub(super) struct Hits {
    // Renderers binary-search these ranges by byte offset. Navigation may use a
    // separate rank order without converting the highlight data on every frame.
    pub(super) ranges: Vec<Range<usize>>,
    ranked: Option<(Vec<usize>, Vec<usize>)>,
}

impl Hits {
    pub(super) fn ordered(ranges: Vec<Range<usize>>) -> Self {
        Self {
            ranges,
            ranked: None,
        }
    }

    fn ranked(mut scored: Vec<(u16, Range<usize>)>) -> Self {
        scored.sort_unstable_by_key(|(_, span)| span.start);
        let mut order: Vec<_> = (0..scored.len()).collect();
        order.sort_unstable_by_key(|&index| (Reverse(scored[index].0), index));
        let mut positions = vec![0; order.len()];
        for (rank, &index) in order.iter().enumerate() {
            positions[index] = rank;
        }
        Self {
            ranges: scored.into_iter().map(|(_, span)| span).collect(),
            ranked: Some((order, positions)),
        }
    }

    pub(super) fn range(&self, position: usize) -> &Range<usize> {
        &self.ranges[self
            .ranked
            .as_ref()
            .map_or(position, |(order, _)| order[position])]
    }

    pub(super) fn position(&self, index: usize) -> usize {
        self.ranked
            .as_ref()
            .map_or(index, |(_, positions)| positions[index])
    }

    pub(super) fn position_at(&self, cursor: usize) -> Option<usize> {
        let index = self
            .ranges
            .partition_point(|range| range.start <= cursor)
            .checked_sub(1)?;
        let range = &self.ranges[index];
        (range.start == cursor || range.contains(&cursor)).then(|| self.position(index))
    }

    pub(super) fn is_ranked(&self) -> bool {
        self.ranked.is_some()
    }
}

fn fuzzy_hits(
    query: &str,
    text: &str,
    canceled: &AtomicBool,
    ignore_case: bool,
) -> Result<Hits, String> {
    const WORK_BUDGET: usize = 64 * 1024 * 1024;
    let deadline = Instant::now() + Duration::from_millis(750);
    // Nucleo scores scalar sequences. Encode exceptional clusters as opaque
    // symbols so a shared first scalar cannot turn two graphemes into one hit.
    const OPAQUE: u32 = 0xF0000;
    const MISSING: char = '\u{ffffd}';
    let plain = |g: &str| {
        let mut scalars = g.chars();
        let first = scalars.next()?;
        (scalars.next().is_none() && !(OPAQUE..=u32::from(MISSING)).contains(&u32::from(first)))
            .then_some(first)
    };
    fn cluster_key(g: &str, ignore_case: bool) -> std::borrow::Cow<'_, str> {
        if ignore_case
            && g.chars()
                .any(|c| nucleo_matcher::chars::to_lower_case(c) != c)
        {
            std::borrow::Cow::Owned(
                g.chars()
                    .map(nucleo_matcher::chars::to_lower_case)
                    .collect(),
            )
        } else {
            std::borrow::Cow::Borrowed(g)
        }
    }
    let mut tokens = HashMap::new();
    let encoded: String = query
        .graphemes(true)
        .map(|g| {
            plain(g).unwrap_or_else(|| {
                let next = char::from_u32(OPAQUE + tokens.len() as u32).expect("bounded query");
                *tokens.entry(cluster_key(g, ignore_case)).or_insert(next)
            })
        })
        .collect();
    let atom = Atom::new(
        &encoded,
        if ignore_case {
            CaseMatching::Ignore
        } else {
            CaseMatching::Respect
        },
        Normalization::Smart,
        AtomKind::Fuzzy,
        false,
    );
    let needle_len = atom.needle_text().len();
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut budget = WORK_BUDGET;
    let mut scores = Vec::new();
    let mut offsets = Vec::new();
    let mut chars = Vec::new();
    let mut segments = Vec::new();
    let mut indices = Vec::new();
    let mut base = 0;
    for row in text.split_inclusive('\n') {
        if canceled.load(Ordering::Relaxed) {
            return Err("Search canceled".into());
        }
        if Instant::now() >= deadline {
            return Err("Fuzzy search timed out".into());
        }
        let line = row
            .strip_suffix('\n')
            .map_or(row, |line| line.strip_suffix('\r').unwrap_or(line));
        let ascii = line.is_ascii();
        let haystack = if ascii {
            Utf32Str::Ascii(line.as_bytes())
        } else {
            chars.clear();
            offsets.clear();
            for (offset, g) in line.grapheme_indices(true) {
                if offsets.len() % 4096 == 0 {
                    if canceled.load(Ordering::Relaxed) {
                        return Err("Search canceled".into());
                    }
                    if Instant::now() >= deadline {
                        return Err("Fuzzy search timed out".into());
                    }
                }
                offsets.push(offset);
                chars.push(
                    plain(g)
                        .or_else(|| {
                            (!tokens.is_empty())
                                .then(|| tokens.get(cluster_key(g, ignore_case).as_ref()).copied())
                                .flatten()
                        })
                        .unwrap_or(MISSING),
                );
            }
            offsets.push(line.len());
            Utf32Str::Unicode(&chars)
        };
        let byte = |at| if ascii { at } else { offsets[at] };
        segments.push(0..haystack.len());
        while let Some(span) = segments.pop() {
            if needle_len == 0 || span.len() < needle_len {
                continue;
            }
            if canceled.load(Ordering::Relaxed) {
                return Err("Search canceled".into());
            }
            if Instant::now() >= deadline {
                return Err("Fuzzy search timed out".into());
            }
            budget = budget
                .checked_sub(span.len().saturating_mul(needle_len))
                .ok_or("Fuzzy search work limit exceeded")?;
            indices.clear();
            let Some(score) =
                atom.indices(haystack.slice(span.clone()), &mut matcher, &mut indices)
            else {
                continue;
            };
            let start = span.start + *indices.first().unwrap() as usize;
            let end = span.start + *indices.last().unwrap() as usize + 1;
            if scores.len() == MAX_HITS {
                return Err("Too many search matches".into());
            }
            scores.push((score, base + byte(start)..base + byte(end)));
            // Keep the best alignment and discover further disjoint hits on
            // either side. Each retained span therefore represents one hit.
            if start - span.start >= needle_len {
                segments.push(span.start..start);
            }
            if span.end - end >= needle_len {
                segments.push(end..span.end);
            }
        }
        base += row.len();
    }
    Ok(Hits::ranked(scores))
}
