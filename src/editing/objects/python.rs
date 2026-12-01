use super::{BUDGET, MAX_BYTES, ObjectKind, TextObject, checked_range, parse, whole_node};
use crate::document::Document;
use std::{ops::Range, time::Instant};
use tree_sitter::Node;

pub(super) fn object(
    doc: &Document,
    at: usize,
    object: TextObject,
    last_line: usize,
) -> Option<(Range<usize>, bool)> {
    if doc.len() > MAX_BYTES || !matches!(doc.path()?.extension()?.to_str()?, "py" | "pyi") {
        return None;
    }
    let deadline = Instant::now() + BUDGET;
    let text = doc.slice(0..doc.len());
    let tree = parse(&text, tree_sitter_python::LANGUAGE.into(), deadline)?;
    let root = tree.root_node();
    if object.kind == ObjectKind::Docstring {
        let string = docstring(root, at)?;
        if string.kind() == "concatenated_string" {
            // The contents are not one contiguous slice without their quotes.
            // `ay` can still select the complete chain as one range.
            if !object.around || string.has_error() {
                return None;
            }
            let mut cursor = string.walk();
            for part in string
                .named_children(&mut cursor)
                .filter(|part| part.kind() != "comment")
            {
                if Instant::now() >= deadline {
                    return None;
                }
                quote_bounds(&text, part)?;
            }
            return checked_range(doc, string.byte_range(), false, deadline);
        }
        let (start, end) = quote_bounds(&text, string)?;
        let range = if object.around {
            string.byte_range()
        } else {
            let open = start.end_byte();
            let close = end.start_byte();
            let mut range = open..close;
            let first = doc.line_of(open);
            let last = doc.line_of(close);
            if first < last {
                if text[open..doc.line_end(first)].trim().is_empty() {
                    range.start = doc.line_start(first + 1);
                }
                if text[doc.line_start(last)..close].trim().is_empty() {
                    range.end = doc.line_end(last - 1);
                }
            }
            if range.start > range.end {
                return None;
            }
            range
        };
        return checked_range(doc, range, false, deadline);
    }
    let kind = if object.kind == ObjectKind::Class {
        "class_definition"
    } else {
        "function_definition"
    };
    let limit = doc.line_end(last_line);
    let mut cursor = root.walk();
    let mut containing = None;
    let mut ahead = None;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let node = cursor.node();
        if node.start_byte() > limit {
            break;
        }
        let definition = match node.kind() {
            "decorated_definition" => node.child_by_field_name("definition"),
            k if k == kind
                && node
                    .parent()
                    .is_none_or(|p| p.kind() != "decorated_definition") =>
            {
                Some(node)
            }
            _ => None,
        };
        if let Some(definition) = definition.filter(|d| d.kind() == kind && !node.has_error()) {
            if node.start_byte() <= at && at < node.end_byte() {
                containing = Some((definition, node));
            } else if at < node.start_byte() && ahead.is_none() {
                ahead = Some((definition, node));
            }
        }
        if node.end_byte() > at && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break;
            }
        }
        if cursor.node() == root {
            break;
        }
    }
    let (node, outer) = containing.or(ahead)?;
    let (range, linewise) = if object.around {
        whole_node(doc, &text, outer.start_byte(), outer.end_byte())
    } else {
        (node.child_by_field_name("body")?.byte_range(), false)
    };
    checked_range(doc, range, linewise, deadline)
}

fn quote_bounds<'tree>(text: &str, string: Node<'tree>) -> Option<(Node<'tree>, Node<'tree>)> {
    let start = string.named_child(0)?;
    let end = string.named_child(string.named_child_count().checked_sub(1)?)?;
    (!string.has_error()
        && start.kind() == "string_start"
        && end.kind() == "string_end"
        && !text[start.byte_range()]
            .trim_end_matches(['\'', '"'])
            .contains(['f', 'F', 'b', 'B', 't', 'T']))
    .then_some((start, end))
}

fn docstring(root: Node<'_>, at: usize) -> Option<Node<'_>> {
    let mut enclosing = root.descendant_for_byte_range(at, at.checked_add(1)?)?;
    while enclosing.kind() != "string" {
        enclosing = enclosing.parent()?;
    }
    let mut statement = enclosing.parent()?;
    if statement.kind() == "concatenated_string" {
        enclosing = statement;
        statement = statement.parent()?;
    }
    while statement.kind() == "parenthesized_expression" {
        // Comments inside parentheses are trivia, not another expression.
        let mut cursor = statement.walk();
        if statement
            .named_children(&mut cursor)
            .filter(|node| node.kind() != "comment")
            .count()
            != 1
        {
            return None;
        }
        statement = statement.parent()?;
    }
    let body = statement.parent()?;
    if statement.kind() != "expression_statement" || statement.named_child_count() != 1 {
        return None;
    }
    if body.kind() != "module"
        && !(body.kind() == "block"
            && body
                .parent()
                .is_some_and(|p| matches!(p.kind(), "function_definition" | "class_definition")))
    {
        return None;
    }
    let mut cursor = body.walk();
    let first = body
        .named_children(&mut cursor)
        .find(|node| node.kind() != "comment")?;
    (first == statement).then_some(enclosing)
}
