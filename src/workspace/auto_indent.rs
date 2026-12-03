//! Choose the whitespace to insert on a new line, independent of presentation.
use crate::document::Document;
use std::time::{Duration, Instant};
use tree_sitter::{ParseOptions, ParseState, Parser};

// Also used to budget a counted insert; never expand arbitrary whitespace runs.
pub(super) const MAX_AUTO_INDENT: usize = 1024;
const MAX_PARSE_BYTES: usize = 64 * 1024;
const PARSE_BUDGET: Duration = Duration::from_millis(2);
const SMALL_PARSE_BYTES: usize = 1024;
const SMALL_PARSE_CHECKPOINTS: usize = 32;

pub(super) struct SyntaxBudget {
    deadline: Instant,
    small_parses: usize,
}

impl SyntaxBudget {
    pub(super) fn new() -> Self {
        // Counted insert shares one budget across its generated newlines.
        Self {
            deadline: Instant::now() + Duration::from_millis(10),
            small_parses: 2,
        }
    }

    fn next_parse(&mut self, bytes: usize) -> Option<ParseLimit> {
        // On tiny files, bound parser work instead of making indentation
        // depend on process scheduling or cold parser initialization.
        if bytes <= SMALL_PARSE_BYTES && self.small_parses > 0 {
            self.small_parses -= 1;
            return Some(ParseLimit::Checkpoints(SMALL_PARSE_CHECKPOINTS));
        }
        let now = Instant::now();
        (now < self.deadline).then(|| ParseLimit::Time(self.deadline.min(now + PARSE_BUDGET)))
    }
}

enum ParseLimit {
    Time(Instant),
    Checkpoints(usize),
}

impl ParseLimit {
    fn expired(&self) -> bool {
        matches!(self, Self::Time(deadline) if Instant::now() >= *deadline)
    }

    fn checkpoint(&mut self) -> bool {
        match self {
            Self::Checkpoints(left) => {
                *left = left.saturating_sub(1);
                *left == 0
            }
            Self::Time(_) => self.expired(),
        }
    }
}

pub(super) fn indentation(document: &Document, line: usize, end: usize) -> String {
    let start = document.line_start(line);
    let leading = document
        .snapshot()
        .byte_slice(start..end)
        .bytes()
        .take(MAX_AUTO_INDENT)
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    document.slice(start..start + leading)
}

pub(super) fn after_break(
    document: &Document,
    line: usize,
    end: usize,
    budget: &mut SyntaxBudget,
) -> String {
    let mut indent = indentation(document, line, end);
    let start = document.line_start(line);
    let unit = document.indent_unit();
    if indent.len() + unit.len() <= MAX_AUTO_INDENT
        && document.len() <= MAX_PARSE_BYTES
        && let Some(syntax) = BlockSyntax::for_document(document)
        && opens_block(document, start, end, syntax, budget)
    {
        indent.push_str(unit);
    }
    indent
}

#[derive(Clone, Copy)]
enum BlockSyntax {
    Rust,
    Python,
}

impl BlockSyntax {
    fn for_document(document: &Document) -> Option<Self> {
        match document.path()?.extension()?.to_str()? {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            _ => None,
        }
    }

    fn grammar(self) -> tree_sitter::Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }

    fn opener(self) -> u8 {
        match self {
            Self::Rust => b'{',
            Self::Python => b':',
        }
    }

    fn is_opener(self, token: tree_sitter::Node<'_>) -> bool {
        match self {
            Self::Rust => token.kind() == "{",
            Self::Python => {
                token.kind() == ":"
                    && token.parent().is_some_and(|parent| {
                        matches!(
                            parent.kind(),
                            "function_definition"
                                | "class_definition"
                                | "if_statement"
                                | "elif_clause"
                                | "else_clause"
                                | "for_statement"
                                | "while_statement"
                                | "with_statement"
                                | "try_statement"
                                | "except_clause"
                                | "finally_clause"
                                | "match_statement"
                                | "case_clause"
                        )
                    })
            }
        }
    }
}

fn opens_block(
    document: &Document,
    start: usize,
    end: usize,
    syntax: BlockSyntax,
    budget: &mut SyntaxBudget,
) -> bool {
    // Most lines cannot add an indent, regardless of syntax.
    if !document
        .snapshot()
        .byte_slice(start..end)
        .bytes()
        .any(|byte| byte == syntax.opener())
    {
        return false;
    }
    let Some(mut limit) = budget.next_parse(document.len()) else {
        return false;
    };
    let text = document.slice(0..document.len());
    let bytes = text.as_bytes();
    let mut parser = Parser::new();
    parser
        .set_language(&syntax.grammar())
        .expect("bundled grammar is compatible with Tree-sitter");
    let mut expired = |_: &ParseState| limit.checkpoint();
    let Some(tree) = parser.parse_with_options(
        &mut |offset, _| &bytes[offset..],
        None,
        Some(ParseOptions::new().progress_callback(&mut expired)),
    ) else {
        return false;
    };
    let root = tree.root_node();
    let mut before = end;
    while before > start && !limit.expired() {
        before -= 1;
        if bytes[before].is_ascii_whitespace() {
            continue;
        }
        let Some(token) = root.descendant_for_byte_range(before, before + 1) else {
            break;
        };
        let mut ancestor = Some(token);
        let mut comment = None;
        while let Some(node) = ancestor {
            if matches!(node.kind(), "line_comment" | "block_comment" | "comment") {
                comment = Some(node.start_byte());
            }
            if limit.expired() {
                return false;
            }
            ancestor = node.parent();
        }
        if let Some(comment_start) = comment {
            before = comment_start;
        } else {
            return token.byte_range() == (before..before + 1) && syntax.is_opener(token);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_source_has_bounded_parse_work_even_after_the_clock_budget_expires() {
        let source = Document::from_text("fn main() {\r\n    run();\r\n}\r\n");
        let mut budget = SyntaxBudget::new();
        budget.deadline = Instant::now();
        let end = source.line_end(0);
        for _ in 0..2 {
            assert!(opens_block(&source, 0, end, BlockSyntax::Rust, &mut budget));
        }
        assert!(!opens_block(
            &source,
            0,
            end,
            BlockSyntax::Rust,
            &mut budget
        ));
    }
}
