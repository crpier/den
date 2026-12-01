use std::{
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};
use tree_sitter::{Node, ParseOptions, ParseState, Parser, Tree};
use tree_sitter_md::{INLINE_LANGUAGE, LANGUAGE};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Prose {
    Markdown,
    Commit,
    Plain,
}

impl Prose {
    pub(super) fn for_path(path: Option<&Path>) -> Self {
        let Some(path) = path else { return Self::Plain };
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some(
                "COMMIT_EDITMSG"
                    | "MERGE_MSG"
                    | "TAG_EDITMSG"
                    | "NOTES_EDITMSG"
                    | "EDIT_DESCRIPTION"
            )
        ) {
            Self::Commit
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            })
        {
            Self::Markdown
        } else {
            Self::Plain
        }
    }
}

const MAX_WORD: usize = 128;

pub(super) fn valid_word(word: &str) -> bool {
    word.len() <= MAX_WORD
        && word.chars().next().is_some_and(char::is_alphabetic)
        && word.chars().filter(|ch| ch.is_alphabetic()).count() >= 2
        && word
            .chars()
            .all(|ch| ch.is_alphabetic() || matches!(ch, '\'' | '’' | '\u{300}'..='\u{36f}'))
}

pub(super) fn dictionary_word(word: &str) -> String {
    word.replace('’', "'")
}

pub(super) fn words(text: &str, prose: Prose) -> Option<Vec<Range<usize>>> {
    let mut excluded = Vec::new();
    match prose {
        Prose::Markdown => exclude_markdown(text, &mut excluded)?,
        Prose::Commit => {
            let mut start = 0;
            for line in text.split_inclusive('\n') {
                if line.starts_with("diff --git ")
                    || (line.starts_with('#')
                        && line.contains("------------------------ >8 ------------------------"))
                {
                    excluded.push(start..text.len());
                    break;
                }
                if line.starts_with('#') {
                    excluded.push(start..start + line.len());
                }
                start += line.len();
            }
        }
        Prose::Plain => {}
    }
    excluded.sort_unstable_by_key(|range| range.start);
    let mut result = Vec::new();
    let mut start = 0;
    for range in excluded
        .into_iter()
        .chain(std::iter::once(text.len()..text.len()))
    {
        if range.start > start {
            let offset = start;
            let mut token_start = offset;
            for token in text[offset..range.start].split_inclusive(char::is_whitespace) {
                if !token.contains("://") && !token.contains('@') && !token.contains("www.") {
                    result.extend(
                        token
                            .unicode_word_indices()
                            .filter(|(_, word)| valid_word(word))
                            .map(|(at, word)| token_start + at..token_start + at + word.len()),
                    );
                }
                token_start += token.len();
            }
        }
        start = start.max(range.end);
    }
    Some(result)
}

fn exclude_markdown(text: &str, excluded: &mut Vec<Range<usize>>) -> Option<()> {
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut parser = Parser::new();
    parser.set_language(&LANGUAGE.into()).ok()?;
    let block_tree = parse(&mut parser, text, deadline)?;
    let mut inline_ranges = Vec::new();
    walk(block_tree.root_node(), |node| match node.kind() {
        "fenced_code_block"
        | "indented_code_block"
        | "html_block"
        | "link_reference_definition"
        | "minus_metadata"
        | "plus_metadata" => {
            excluded.push(node.byte_range());
            false
        }
        "inline" | "pipe_table_cell" => {
            inline_ranges.push(node.range());
            false
        }
        _ => true,
    });
    parser.set_language(&INLINE_LANGUAGE.into()).ok()?;
    for range in inline_ranges {
        if range.start_byte == range.end_byte {
            continue;
        }
        parser.set_included_ranges(&[range]).ok()?;
        let inline = parse(&mut parser, text, deadline)?;
        walk(inline.root_node(), |node| match node.kind() {
            "code_span"
            | "link_destination"
            | "link_label"
            | "uri_autolink"
            | "email_autolink"
            | "html_tag"
            | "entity_reference"
            | "numeric_character_reference" => {
                excluded.push(node.byte_range());
                false
            }
            _ => true,
        });
    }
    Some(())
}

fn parse(parser: &mut Parser, text: &str, deadline: Instant) -> Option<Tree> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut expired = |_: &ParseState| Instant::now() >= deadline;
    parser.parse_with_options(
        &mut |byte, _| &text.as_bytes()[byte..],
        None,
        Some(ParseOptions::new().progress_callback(&mut expired)),
    )
}

fn walk(root: Node<'_>, mut descend: impl FnMut(Node<'_>) -> bool) {
    let mut cursor = root.walk();
    loop {
        if descend(cursor.node()) && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(text: &str, prose: Prose) -> Vec<&str> {
        words(text, prose)
            .unwrap()
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn preserves_unicode_offsets_and_skips_markdown_non_prose() {
        let text = "# Héadline\r\n\r\nThe `bad_symbol` [lable](https://somewhere.invalid) can’t. &amp;\r\n\r\n\
                    ```rust\r\nnotprose\r\n```\r\n\r\n    indentedcode\r\n\r\n<https://autolink.invalid> https://bare.invalid";
        assert_eq!(
            tokens(text, Prose::Markdown),
            ["Héadline", "The", "lable", "can’t"]
        );
    }

    #[test]
    fn commit_ignores_git_comments_and_verbose_diff() {
        assert_eq!(
            tokens(
                "Fix café\n\n# Committing\nDocument the behavior\ndiff --git x y\n+notprose",
                Prose::Commit
            ),
            ["Fix", "café", "Document", "the", "behavior"]
        );
        assert_eq!(
            tokens(
                "Fix café\n# ------------------------ >8 ------------------------\nignored",
                Prose::Commit
            ),
            ["Fix", "café"]
        );
    }
}
