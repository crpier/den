//! Bounded, literal tool details for agent transcripts.
use std::io;

use serde_json::Value;

const MAX_DETAIL: usize = 2048;
const MAX_LINES: usize = 12;

pub(super) fn call(name: &str, arguments: Option<&Value>) -> String {
    let mut row = label(name, "called");
    if let Some(args) = arguments {
        let mut bytes = ArgumentPreview(Vec::new());
        let clipped = serde_json::to_writer(&mut bytes, args).is_err();
        let args = String::from_utf8_lossy(&bytes.0);
        detail(&mut row, std::iter::once(args.as_ref()), clipped);
    }
    row
}

pub(super) fn result<'a>(
    name: &str,
    error: Option<bool>,
    text: impl IntoIterator<Item = &'a str>,
    truncated: bool,
) -> String {
    let mut row = label(
        name,
        match error {
            Some(true) => "error",
            Some(false) => "finished",
            None => "result",
        },
    );
    detail(&mut row, text, truncated);
    row
}

pub(super) fn label(name: &str, state: &str) -> String {
    let name: String = name
        .chars()
        .take(80)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':') {
                ch
            } else {
                '?'
            }
        })
        .collect();
    let name = if name.is_empty() { "unknown" } else { &name };
    format!("**Tool: {name} · {state}**")
}

fn detail<'a>(row: &mut String, text: impl IntoIterator<Item = &'a str>, mut truncated: bool) {
    let mut budget = MAX_DETAIL;
    for (lines, line) in text.into_iter().flat_map(str::lines).enumerate() {
        if lines == MAX_LINES || budget == 0 {
            truncated = true;
            break;
        }
        if lines == 0 {
            row.push_str("\n\n");
        }
        row.push_str("    ");
        for ch in line.chars() {
            if ch.len_utf8() > budget {
                truncated = true;
                budget = 0;
                break;
            }
            budget -= ch.len_utf8();
            // Details are literal, not Markdown, and can't inject terminal controls.
            row.push(if ch.is_control() && ch != '\t' {
                '?'
            } else {
                ch
            });
        }
        row.push('\n');
    }
    if truncated {
        row.push_str("\n\n*Tool details truncated.*");
    }
}

struct ArgumentPreview(Vec<u8>);

impl io::Write for ArgumentPreview {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len().min(MAX_DETAIL.saturating_sub(self.0.len()));
        if count == 0 && !bytes.is_empty() {
            return Err(io::Error::other("tool argument preview limit"));
        }
        self.0.extend_from_slice(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_are_literal_and_bounded() {
        let output = "界".repeat(MAX_DETAIL);
        let row = result(
            "read*",
            Some(true),
            ["## [file](file:///test)\x1b", &output],
            false,
        );
        assert!(row.contains("Tool: read? · error"));
        assert!(row.contains("    ## [file](file:///test)?"));
        assert!(!row.contains('\x1b'));
        assert!(row.contains("Tool details truncated"));
        assert!(row.len() < MAX_DETAIL + 150);
        let row = call("read", Some(&serde_json::json!({"path":output})));
        assert!(row.contains("Tool details truncated"));
        assert!(row.len() < MAX_DETAIL + 150);
    }
}
