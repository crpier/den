//! Bounded native Pi tool arguments and results. Neither is read from disk.
use std::{borrow::Cow, io, path::Path, sync::Arc};

use serde_json::Value;

use super::transcript::clipped;
use crate::{
    document::rendered_markdown::{
        PiBlock, PiEntryKind, PiFragment, PiSection, PiTone, PiToolDetail, PiToolDiff, PiToolResult,
    },
    syntax::FenceLanguage,
};

const MAX_ARGUMENT: usize = 16 * 1024;
const MAX_JSON: usize = 2048;
const MAX_PATH: usize = 512;
const INLINE_BYTES: usize = 2048;
const INLINE_LINES: usize = 24;
const PREVIEW: usize = 72;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Display {
    Expanded,
    #[default]
    Collapsed,
    Summary,
}

impl Display {
    pub(super) fn cycle(&mut self) {
        *self = match self {
            Self::Expanded => Self::Collapsed,
            Self::Collapsed => Self::Summary,
            Self::Summary => Self::Expanded,
        };
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Tool {
    pub(super) id: String,
    pub(super) name: String,
    path: Option<Arc<str>>,
    path_clipped: bool,
    args: Arguments,
}

#[derive(PartialEq, Eq)]
enum Arguments {
    Bash {
        command: Bounded,
        timeout: Option<u64>,
    },
    Read {
        offset: Option<u64>,
        limit: Option<u64>,
    },
    Edit {
        edits: Vec<(Bounded, Bounded)>,
        clipped: bool,
    },
    Write(Bounded),
    Other(Bounded),
    None,
}

#[derive(Default, PartialEq, Eq)]
struct Bounded {
    text: String,
    clipped: bool,
}

impl Bounded {
    fn new(text: &str, budget: usize) -> Self {
        let prefix = clipped(text, budget);
        Self {
            text: prefix.to_owned(),
            clipped: prefix.len() < text.len(),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) error: bool,
    pub(super) partial: bool,
    result: Option<PiToolResult>,
    diff: Option<PiToolDiff>,
}

impl Outcome {
    pub(super) fn parse(value: &Value, error: bool, partial: bool, budget: usize) -> Self {
        let details = &value["details"];
        let mut text = String::new();
        let mut den_clipped = false;
        let mut non_text = false;
        let content = &value["content"];
        let result = if let Some(content) = content.as_str().or_else(|| value.as_str()) {
            den_clipped = append(&mut text, content, budget);
            true
        } else if let Some(blocks) = content.as_array() {
            // Count blocks as well as bytes: a large payload may contain many empty items.
            const MAX_ITEMS: usize = 256;
            den_clipped = blocks.len() > MAX_ITEMS;
            for block in blocks.iter().take(MAX_ITEMS) {
                if let Some(part) = block["text"].as_str().filter(|_| block["type"] == "text") {
                    den_clipped |= append(&mut text, part, budget);
                } else {
                    non_text = true;
                }
            }
            true
        } else {
            false
        };
        let diff = details["diff"].as_str().map(|diff| {
            let prefix = clipped(diff, budget.saturating_sub(text.len()).min(MAX_ARGUMENT));
            PiToolDiff {
                text: Arc::from(prefix),
                partial,
                clipped: prefix.len() < diff.len(),
            }
        });
        let result = result.then(|| PiToolResult {
            text: text.into(),
            partial,
            error,
            den_clipped,
            non_text,
            pi_clipped: details["truncation"]["truncated"] == true || details["truncated"] == true,
        });
        Self {
            error,
            partial,
            result,
            diff,
        }
    }

    pub(super) fn has_payload(&self) -> bool {
        self.result.is_some() || self.diff.is_some()
    }

    // A missing payload is not the same as an explicitly empty result. Keep
    // text actually reported earlier instead of clearing it on a status event.
    pub(super) fn reuse_missing(&mut self, earlier: &mut Self) {
        if !self.has_payload() && earlier.has_payload() {
            self.diff = earlier.diff.take();
            self.result = earlier.result.take();
            self.partial = earlier.partial;
            if let Some(result) = &mut self.result {
                result.error = self.error;
            }
        }
    }

    pub(super) fn len(&self) -> usize {
        self.result.as_ref().map_or(0, |result| result.text.len())
            + self.diff.as_ref().map_or(0, |diff| diff.text.len())
    }
}

impl Tool {
    pub(super) fn call(id: &Value, name: &Value, args: &Value) -> Self {
        Self::parse_call(id, name, args, MAX_PATH)
    }

    pub(super) fn saved_call(id: &Value, name: &Value, args: &Value) -> Self {
        Self::parse_call(id, name, args, 4096)
    }

    fn parse_call(id: &Value, name: &Value, args: &Value, path_limit: usize) -> Self {
        let name = single_line(name.as_str().unwrap_or("unknown"), 80);
        let path = args["path"].as_str().filter(|path| !path.is_empty());
        let path_clipped =
            path.is_some_and(|path| path.len() > path_limit || path.chars().any(char::is_control));
        let path = path.map(|path| {
            if path_clipped {
                Arc::from(path_label(path, path_limit))
            } else {
                Arc::from(path)
            }
        });
        let args = match name.as_str() {
            "bash" => Arguments::Bash {
                command: Bounded::new(args["command"].as_str().unwrap_or_default(), MAX_ARGUMENT),
                timeout: args["timeout"].as_u64(),
            },
            "read" => Arguments::Read {
                offset: args["offset"].as_u64(),
                limit: args["limit"].as_u64(),
            },
            "write" if args["content"].is_string() => Arguments::Write(Bounded::new(
                args["content"].as_str().unwrap_or_default(),
                MAX_ARGUMENT,
            )),
            "edit"
                if args["edits"].is_array()
                    || args["oldText"].is_string()
                    || args["newText"].is_string() =>
            {
                parse_edits(args)
            }
            _ if !args.is_null() => Arguments::Other(argument_json(args)),
            _ => Arguments::None,
        };
        Self {
            id: tool_id(id).to_owned(),
            name,
            path,
            path_clipped,
            args,
        }
    }

    pub(super) fn len(&self) -> usize {
        64 + self.id.len()
            + self.name.len()
            + self.path.as_ref().map_or(0, |path| path.len())
            + match &self.args {
                Arguments::Bash { command, .. }
                | Arguments::Write(command)
                | Arguments::Other(command) => command.text.len(),
                Arguments::Edit { edits, .. } => edits
                    .iter()
                    .map(|(old, new)| old.text.len() + new.text.len() + 64)
                    .sum(),
                _ => 0,
            }
    }

    pub(super) fn row<'a>(
        &'a self,
        key: u64,
        turn: u64,
        entry: Option<Arc<str>>,
        outcome: Option<&'a Outcome>,
        expanded: bool,
        running: bool,
    ) -> PiSection<'a> {
        use PiTone::*;
        let (state, tone) = match outcome {
            Some(outcome) if outcome.error => ("error", Trouble),
            _ if running => ("running", Live),
            Some(outcome)
                if outcome.partial && outcome.result.is_none() && outcome.diff.is_none() =>
            {
                ("no result", Muted)
            }
            Some(outcome) if outcome.partial => ("partial", Live),
            Some(_) => ("finished", Success),
            None => ("called", Muted),
        };
        let mut row = PiSection {
            block: Some(PiBlock::Tool {
                key,
                turn,
                foldable: true,
            }),
            entries: vec![(key, PiEntryKind::Tool, entry.clone())],
            detail: Some(PiToolDetail {
                path: self.path.clone().filter(|_| !self.path_clipped),
                result: outcome.and_then(|outcome| outcome.result.clone()),
                diff: outcome.and_then(|outcome| outcome.diff.clone()),
            }),
            ..PiSection::default()
        };
        if outcome.is_some_and(|outcome| outcome.error) {
            row.entries.push((key, PiEntryKind::Error, entry));
        }
        let verb = match self.name.as_str() {
            "read" => "Read",
            "write" => "Write",
            "edit" => "Edit",
            _ => "Tool:",
        };
        let mut title = vec![(
            format!("{} {verb}", if expanded { '▾' } else { '▸' }).into(),
            Tool,
        )];
        if let Some(path) = self.path.as_deref().filter(|_| verb != "Tool:") {
            title.push((format!(" {}", path_label(path, PREVIEW)).into(), Path));
        } else if verb == "Tool:" {
            title.push((format!(" {}", self.name).into(), Tool));
        }
        title.push((" · ".into(), Muted));
        title.push((state.into(), tone));
        if let Arguments::Read { offset, limit } = &self.args {
            if let Some(offset) = offset {
                title.push((format!(" · offset {offset}").into(), Muted));
            }
            if let Some(limit) = limit {
                title.push((format!(" · limit {limit}").into(), Muted));
            }
        }
        if !expanded && let Arguments::Bash { command, .. } = &self.args {
            let command = single_line(&command.text, PREVIEW);
            if !command.is_empty() {
                title.push((format!(" · {command}").into(), Muted));
            }
        }
        row.fragments.push(PiFragment::Line(title));
        if expanded {
            self.expanded(&mut row, outcome, running);
        }
        row
    }

    fn expanded<'a>(
        &'a self,
        row: &mut PiSection<'a>,
        outcome: Option<&'a Outcome>,
        running: bool,
    ) {
        use PiTone::*;
        let language = self.path.as_deref().and_then(file_language);
        if let Some(path) = self.path.as_deref().filter(|p| {
            p.len() > PREVIEW || !matches!(self.name.as_str(), "read" | "write" | "edit")
        }) {
            row.line(path, Path);
        }
        match &self.args {
            Arguments::Bash { command, timeout } => {
                if let Some(timeout) = timeout {
                    row.line(format!("Timeout: {timeout}s"), Muted);
                }
                row.line("Command", Tool);
                literal(row, &command.text, FenceLanguage::parse("bash"), Plain);
                if command.clipped {
                    row.line("Command clipped by Den.", Muted);
                }
            }
            Arguments::Write(content) => {
                row.line("Requested contents", Tool);
                excerpt(
                    row,
                    &content.text,
                    language,
                    Plain,
                    "Write preview clipped.",
                );
                if content.clipped {
                    row.line("Write arguments clipped by Den.", Muted);
                }
            }
            Arguments::Edit { edits, clipped }
                if outcome.and_then(|outcome| outcome.diff.as_ref()).is_none() =>
            {
                row.line("Requested replacements", Tool);
                requested_edit(row, edits, *clipped);
            }
            Arguments::Other(args) => {
                row.line("Arguments", Tool);
                literal(row, &args.text, FenceLanguage::parse("json"), Plain);
                if args.clipped {
                    row.line("Arguments clipped by Den.", Muted);
                }
            }
            _ => {}
        }
        if let Some(diff) = outcome.and_then(|outcome| outcome.diff.as_ref()) {
            row.line("Reported diff", Tool);
            let text = inline_prefix(&diff.text);
            for line in text.split_terminator('\n') {
                let tone = if line.starts_with('+') {
                    Addition
                } else if line.starts_with('-') {
                    Deletion
                } else {
                    Muted
                };
                literal(row, line, None, tone);
            }
            if diff.clipped || text.len() < diff.text.len() {
                row.line("Diff preview clipped.", Muted);
            }
        }
        match outcome.and_then(|outcome| outcome.result.as_ref()) {
            Some(result) => {
                let (label, tone) = if result.error {
                    ("Error output", Trouble)
                } else if result.partial {
                    (
                        if running {
                            "Live output"
                        } else {
                            "Partial output"
                        },
                        Live,
                    )
                } else {
                    ("Reported output", Tool)
                };
                row.line(label, tone);
                if result.text.is_empty()
                    && !result.non_text
                    && !result.den_clipped
                    && !result.pi_clipped
                {
                    row.line("(empty)", Muted);
                } else {
                    let language = (self.name == "read" && !result.error)
                        .then_some(language)
                        .flatten();
                    excerpt(
                        row,
                        &result.text,
                        language,
                        Plain,
                        "Inline preview clipped · more recorded output available.",
                    );
                }
                for notice in result.notices() {
                    row.line(notice, Muted);
                }
            }
            None => row.line(
                if running {
                    "No output yet."
                } else {
                    "No text result reported."
                },
                Muted,
            ),
        }
    }
}

pub(super) fn tool_id(id: &Value) -> &str {
    id.as_str().filter(|id| id.len() <= 256).unwrap_or_default()
}

fn file_language(path: &str) -> Option<FenceLanguage> {
    let path = Path::new(path);
    match path.file_name()?.to_str()? {
        "Cargo.lock" | "uv.lock" => FenceLanguage::parse("toml"),
        "Dockerfile" => FenceLanguage::parse("dockerfile"),
        name if name.ends_with(".component.html") => FenceLanguage::parse("angular-html"),
        _ => FenceLanguage::parse(path.extension()?.to_str()?),
    }
}

fn literal<'a>(
    row: &mut PiSection<'a>,
    text: impl Into<Cow<'a, str>>,
    language: Option<FenceLanguage>,
    tone: PiTone,
) {
    row.fragments
        .push(PiFragment::Literal(text.into(), language, tone));
}

fn inline_prefix(text: &str) -> &str {
    let text = clipped(text, INLINE_BYTES);
    let end = text
        .match_indices('\n')
        .nth(INLINE_LINES - 1)
        .map_or(text.len(), |(offset, _)| offset + 1);
    &text[..end]
}

fn excerpt<'a>(
    row: &mut PiSection<'a>,
    text: &'a str,
    language: Option<FenceLanguage>,
    tone: PiTone,
    notice: &'static str,
) {
    let prefix = inline_prefix(text);
    if !prefix.is_empty() {
        literal(row, prefix, language, tone);
    }
    if prefix.len() < text.len() {
        row.line(notice, PiTone::Muted);
    }
}

fn requested_edit(row: &mut PiSection<'_>, edits: &[(Bounded, Bounded)], mut was_clipped: bool) {
    let mut budget = INLINE_BYTES;
    let mut lines = INLINE_LINES;
    for (old, new) in edits {
        for (text, prefix, tone) in [(old, "- ", PiTone::Deletion), (new, "+ ", PiTone::Addition)] {
            was_clipped |= text.clipped;
            for line in text.text.split_terminator('\n') {
                if lines == 0 || budget == 0 {
                    was_clipped = true;
                    break;
                }
                let excerpt = clipped(line, budget);
                literal(row, format!("{prefix}{excerpt}"), None, tone);
                budget -= excerpt.len();
                lines -= 1;
                was_clipped |= excerpt.len() < line.len();
            }
        }
    }
    if was_clipped {
        row.line("Replacement preview clipped.", PiTone::Muted);
    }
}

fn parse_edits(args: &Value) -> Arguments {
    let pairs = args["edits"]
        .as_array()
        .map_or(std::slice::from_ref(args), Vec::as_slice);
    let mut edits = Vec::new();
    let mut budget = MAX_ARGUMENT;
    let mut clipped = pairs.len() > INLINE_LINES;
    for pair in pairs.iter().take(INLINE_LINES) {
        let (Some(old), Some(new)) = (pair["oldText"].as_str(), pair["newText"].as_str()) else {
            continue;
        };
        // Reserve room for both sides of a large replacement.
        let old = Bounded::new(old, budget / 2);
        budget -= old.text.len();
        let new = Bounded::new(new, budget);
        budget -= new.text.len();
        clipped |= old.clipped || new.clipped;
        edits.push((old, new));
    }
    if edits.is_empty() {
        Arguments::Other(argument_json(args))
    } else {
        Arguments::Edit { edits, clipped }
    }
}

fn append(text: &mut String, part: &str, budget: usize) -> bool {
    if part.is_empty() {
        return false;
    }
    let separator = if text.is_empty() { "" } else { "\n\n" };
    let part_prefix = clipped(part, budget.saturating_sub(text.len() + separator.len()));
    if !part_prefix.is_empty() {
        text.push_str(separator);
        text.push_str(part_prefix);
    }
    part_prefix.len() < part.len()
}

fn path_label(path: &str, max: usize) -> String {
    // Keep the basename visible without slicing a UTF-8 character.
    let mut label = String::new();
    if path.len() > max {
        let head = clipped(path, max / 3);
        let mut tail = path.len() - (max - head.len() - '…'.len_utf8());
        while !path.is_char_boundary(tail) {
            tail += 1;
        }
        label.push_str(head);
        label.push('…');
        label.push_str(&path[tail..]);
    } else {
        label.push_str(path);
    }
    label
        .chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

fn single_line(text: &str, max: usize) -> String {
    let first = text.split_once('\n').map_or(text, |(first, _)| first);
    let bounded = clipped(first, max);
    let mut line: String = bounded
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect();
    if bounded.len() < text.len() {
        line.push('…');
    }
    line
}

fn argument_json(args: &Value) -> Bounded {
    struct Limit(Vec<u8>);
    impl io::Write for Limit {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            let len = input.len().min(MAX_JSON - self.0.len());
            if len == 0 && !input.is_empty() {
                return Err(io::Error::other("tool argument limit"));
            }
            self.0.extend_from_slice(&input[..len]);
            Ok(len)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Limit(Vec::new());
    let clipped = serde_json::to_writer_pretty(&mut buffer, args).is_err();
    let end = std::str::from_utf8(&buffer.0)
        .err()
        .map_or(buffer.0.len(), |invalid| invalid.valid_up_to());
    buffer.0.truncate(end);
    Bounded {
        text: String::from_utf8(buffer.0).unwrap_or_default(),
        clipped,
    }
}
