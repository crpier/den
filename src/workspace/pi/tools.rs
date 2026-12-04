//! Pi tool invocations are projected on demand from bounded native records.
use serde_json::Value;

use super::transcript::clipped;

const MAX_COMMAND: usize = 16 * 1024;
const MAX_PATH: usize = 512;
const PREVIEW: usize = 72;

#[derive(Default)]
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

pub(super) struct Tool {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) body: Body,
}

pub(super) enum Body {
    Bash {
        command: String,
        timeout: Option<u64>,
        clipped: bool,
    },
    Read {
        path: String,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    Other(String),
    Result {
        text: String,
        clipped: bool,
        error: bool,
    },
}

impl Tool {
    pub(super) fn call(id: &Value, name: &Value, args: &Value) -> Self {
        let name = single_line(name.as_str().unwrap_or("unknown"), 80);
        let body = match name.as_str() {
            "bash" => {
                let command = args["command"].as_str().unwrap_or_default();
                let bounded = clipped(command, MAX_COMMAND);
                Body::Bash {
                    command: bounded.to_owned(),
                    timeout: args["timeout"].as_u64(),
                    clipped: bounded.len() != command.len(),
                }
            }
            "read" => Body::Read {
                path: single_line(args["path"].as_str().unwrap_or("unknown file"), MAX_PATH),
                offset: args["offset"].as_u64(),
                limit: args["limit"].as_u64(),
            },
            _ => Body::Other(if args.is_null() {
                String::new()
            } else {
                super::super::tool_rows::call(&name, Some(args))
                    .split_once("\n\n")
                    .map_or_else(String::new, |(_, detail)| detail.to_owned())
            }),
        };
        Self {
            id: tool_id(id),
            name,
            body,
        }
    }

    pub(super) fn result(message: &Value, text: String, clipped: bool) -> Self {
        Self {
            id: tool_id(&message["toolCallId"]),
            name: single_line(message["toolName"].as_str().unwrap_or("unknown"), 80),
            body: Body::Result {
                text,
                clipped,
                error: message["isError"] == true,
            },
        }
    }

    pub(super) fn len(&self) -> usize {
        self.id.len()
            + self.name.len()
            + 64
            + match &self.body {
                Body::Bash { command, .. } => command.len(),
                Body::Read { path, .. } => path.len(),
                Body::Other(args) => args.len(),
                Body::Result { text, .. } => text.len(),
            }
    }

    pub(super) fn is_result(&self) -> bool {
        matches!(self.body, Body::Result { .. })
    }

    pub(super) fn failed(&self) -> bool {
        matches!(self.body, Body::Result { error: true, .. })
    }

    pub(super) fn render(&self, result: Option<&Self>, expanded: bool, running: bool) -> String {
        let result = result.or_else(|| self.is_result().then_some(self));
        let state = match result {
            Some(outcome) if outcome.failed() => "error",
            Some(_) => "finished",
            None if running => "running",
            None => "called",
        };
        let is_read = self.name == "read" || result.is_some_and(|outcome| outcome.name == "read");
        let mut row = format!(
            "{} **{}{} · {state}**",
            if expanded && !is_read {
                '▾'
            } else if is_read {
                '·'
            } else {
                '▸'
            },
            if is_read { "Read " } else { "Tool: " },
            if let Body::Read { path, .. } = &self.body {
                escape(path)
            } else if is_read {
                "file".into()
            } else {
                escape(&self.name)
            }
        );
        if is_read {
            if let Body::Read { offset, limit, .. } = &self.body {
                if let Some(offset) = offset {
                    row.push_str(&format!(" · offset {offset}"));
                }
                if let Some(limit) = limit {
                    row.push_str(&format!(" · limit {limit}"));
                }
            }
            return row;
        }
        if !expanded {
            if let Body::Bash {
                command, clipped, ..
            } = &self.body
            {
                preview(&mut row, command, *clipped);
            }
            if let Some(Body::Result { text, clipped, .. }) = result.map(|outcome| &outcome.body) {
                preview(&mut row, text, *clipped);
            }
            return row;
        }
        match &self.body {
            Body::Bash {
                command,
                timeout,
                clipped,
            } => {
                if let Some(timeout) = timeout {
                    row.push_str(&format!("\n\nTimeout: {timeout}s"));
                }
                literal(&mut row, "Command", command, *clipped);
            }
            Body::Other(args) if !args.is_empty() => {
                row.push_str("\n\nArguments\n\n");
                row.push_str(args);
            }
            _ => {}
        }
        if let Some(Body::Result { text, clipped, .. }) = result.map(|outcome| &outcome.body) {
            literal(&mut row, "Output", text, *clipped);
        }
        row
    }
}

fn tool_id(id: &Value) -> String {
    id.as_str()
        .filter(|id| id.len() <= 256)
        .unwrap_or_default()
        .to_owned()
}

fn preview(row: &mut String, text: &str, clipped: bool) {
    let mut preview = single_line(text, PREVIEW);
    if clipped && !preview.ends_with('…') {
        preview.push('…');
    }
    if !preview.is_empty() {
        row.push_str(" · ");
        row.push_str(&escape(&preview));
    }
}

fn single_line(text: &str, max: usize) -> String {
    let first = text.split_once('\n').map_or(text, |(first, _)| first);
    let bounded = clipped(first, max);
    let mut result: String = bounded
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect();
    if bounded.len() != text.len() {
        result.push('…');
    }
    result
}

fn escape(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}

fn literal(row: &mut String, label: &str, text: &str, clipped: bool) {
    row.push_str("\n\n");
    row.push_str(label);
    if text.is_empty() && !clipped {
        row.push_str(": (empty)");
        return;
    }
    row.push_str("\n\n");
    for line in text.split_terminator('\n') {
        row.push_str("    ");
        row.extend(line.trim_end_matches('\r').chars().map(|ch| {
            if ch.is_control() && ch != '\t' {
                '?'
            } else {
                ch
            }
        }));
        row.push('\n');
    }
    if clipped {
        row.push_str("\n*Tool details truncated.*");
    }
}
