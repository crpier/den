//! Bounded plain-text display of LSP hover content.
use serde_json::Value;

const MAX_CHARS: usize = 8192;

pub(super) fn text(reply: &Value) -> String {
    let contents = &reply["contents"];
    let parts = contents
        .as_array()
        .map_or_else(|| std::slice::from_ref(contents), Vec::as_slice);
    let mut remaining = MAX_CHARS;
    let mut output = String::new();
    for part in parts.iter().take(16) {
        let Some(value) = part.as_str().or_else(|| part["value"].as_str()) else {
            continue;
        };
        let markdown = part.is_string() || part["kind"] == "markdown";
        // Enforce the input limit before scanning lines or normalizing text.
        let bounded: String = value.chars().take(remaining).collect();
        remaining = remaining.saturating_sub(bounded.chars().count() + 2);
        let mut clean = String::new();
        for line in bounded.lines() {
            if markdown && line.trim_start().starts_with("```") {
                continue;
            }
            for ch in line.chars() {
                match ch {
                    '\t' => clean.push(' '),
                    ch if !ch.is_control() => clean.push(ch),
                    _ => {}
                }
            }
            clean.push('\n');
        }
        let clean = clean.trim();
        if !clean.is_empty() {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            output.push_str(clean);
        }
        if remaining == 0 {
            break;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hover_reads_markup_and_legacy_sections_without_control_bytes() {
        assert_eq!(
            text(
                &json!({"contents": {"kind":"markdown", "value":"```rust\nfn double(n: i32) -> i32\n```\n\nDouble the value."}})
            ),
            "fn double(n: i32) -> i32\n\nDouble the value."
        );
        assert_eq!(
            text(&json!({"contents": [{"language":"rust","value":"fn demo()"}, "text\u{1b}"]})),
            "fn demo()\n\ntext"
        );
        assert!(text(&Value::Null).is_empty());
        assert_eq!(
            text(&json!({"contents": "a".repeat(MAX_CHARS + 1)})).len(),
            MAX_CHARS
        );
    }
}
