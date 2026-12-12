use super::super::subprocess;
use std::{path::Path, time::Duration};

const BACKEND_ERROR: &str =
    "Hunspell and a local dictionary are required; :health hunspell; install both and retry z=";
const MAX_SUGGESTIONS: usize = 8;

async fn run(mode: &str, input: &str, limit: usize) -> Result<String, &'static str> {
    let args = [mode, "-i", "UTF-8", "--no-default-personal"];
    // Do not let Hunspell discover dictionaries relative to a project directory.
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        subprocess::run(
            "hunspell",
            &args,
            Path::new("/"),
            Some(input.as_bytes()),
            limit,
        ),
    )
    .await
    .map_err(|_| "Hunspell timed out")?;
    let output = result.map_err(|_| BACKEND_ERROR)?;
    if !output.status.success() {
        return Err(BACKEND_ERROR);
    }
    String::from_utf8(output.stdout).map_err(|_| "Hunspell returned invalid UTF-8")
}

pub(super) async fn misspellings(input: &str) -> Result<String, &'static str> {
    // -w treats each line as one complete dictionary word, and does not
    // calculate suggestions for every mark in the buffer.
    run("-w", input, input.len().max(4096)).await
}

pub(super) async fn suggestions(word: &str) -> Result<Vec<String>, &'static str> {
    // '^' forces text processing even if the input starts like a command.
    let response = run("-a", &format!("^{word}\n"), 16 * 1024).await?;
    parse_suggestions(&response, word).ok_or("Hunspell returned an invalid response")
}

fn parse_suggestions(response: &str, word: &str) -> Option<Vec<String>> {
    let mut lines = response.lines();
    if !lines.next()?.starts_with("@(#)") {
        return None;
    }
    let mut options = Vec::new();
    for line in lines {
        let Some((record, suggestions)) = line.split_once(": ") else {
            continue;
        };
        let mut fields = record.split_ascii_whitespace();
        if !matches!(fields.next(), Some("&" | "?")) || fields.next() != Some(word) {
            continue;
        }
        for suggestion in suggestions.split(", ").map(str::trim) {
            if !suggestion.is_empty()
                && suggestion.len() <= 128
                && suggestion != word
                && !suggestion.chars().any(char::is_control)
                && !options.iter().any(|s| s == suggestion)
            {
                options.push(suggestion.to_owned());
                if options.len() == MAX_SUGGESTIONS {
                    return Some(options);
                }
            }
        }
    }
    Some(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ordered_corrections_for_the_exact_word_only() {
        let response = "@(#) International Ispell\n& wrld 4 1: world, World, world, world wide, b\x1b[31m\n& unrelated 1 2: other\n\n";
        assert_eq!(
            parse_suggestions(response, "wrld").unwrap(),
            ["world", "World", "world wide"]
        );
        assert!(parse_suggestions(response, "unrelated").unwrap() == ["other"]);
        assert!(parse_suggestions("# wrld 1\n", "wrld").is_none());
    }
}
