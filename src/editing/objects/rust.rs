//! Rust function text objects. Parse the current document, including unsaved changes.
use super::{BUDGET, MAX_BYTES, checked_range, parse, whole_node};
use crate::document::Document;
use std::{ops::Range, time::Instant};
use tree_sitter::Node;

fn source(doc: &Document) -> Option<String> {
    (doc.len() <= MAX_BYTES && doc.path()?.extension()? == "rs").then(|| doc.slice(0..doc.len()))
}

pub(super) fn function(doc: &Document, at: usize, around: bool) -> Option<(Range<usize>, bool)> {
    let deadline = Instant::now() + BUDGET;
    let text = source(doc)?;
    let tree = parse(&text, tree_sitter_rust::LANGUAGE.into(), deadline)?;
    let end_line = super::last_search_line(doc, at);
    let end = doc.line_start((end_line + 1).min(doc.line_count()));
    let (node, start) = find(tree.root_node(), at, end, end_line, deadline)?;
    if node.has_error() {
        return None;
    }
    let body = node.child_by_field_name("body")?;
    let open = body.child(0)?;
    let close = body.child(body.child_count().checked_sub(1)?)?;
    if open.kind() != "{" || close.kind() != "}" || open.is_missing() || close.is_missing() {
        return None;
    }
    let (range, linewise) = if around {
        whole_node(doc, &text, start, node.end_byte())
    } else {
        let start = open.end_byte();
        let interior = &text[start..close.start_byte()];
        let trimmed = interior.trim_matches(|c: char| c.is_ascii_whitespace());
        let offset = start + interior.len()
            - interior
                .trim_start_matches(|c: char| c.is_ascii_whitespace())
                .len();
        (offset..offset + trimmed.len(), false)
    };
    checked_range(doc, range, linewise, deadline)
}

pub(super) fn parameter(
    doc: &Document,
    at: usize,
    around: bool,
    end_line: usize,
) -> Option<(Range<usize>, bool)> {
    let deadline = Instant::now() + BUDGET;
    let text = source(doc)?;
    let tree = parse(&text, tree_sitter_rust::LANGUAGE.into(), deadline)?;
    let mut list = tree
        .root_node()
        .descendant_for_byte_range(at, at.checked_add(1)?)?;
    while !matches!(list.kind(), "parameters" | "arguments") {
        list = list.parent()?;
    }
    if list.has_error() {
        return None;
    }
    let mut walk = list.walk();
    let mut previous: Option<Range<usize>> = None;
    let mut chosen: Option<Range<usize>> = None;
    let mut attributes = None;
    let mut following = None;
    for child in list.children(&mut walk) {
        if Instant::now() >= deadline {
            return None;
        }
        match child.kind() {
            "attribute_item" => {
                attributes.get_or_insert(child.start_byte());
                continue;
            }
            "line_comment" | "block_comment" => continue,
            "_" => {}
            _ if !child.is_named() => continue,
            _ => {}
        }
        let range = attributes.take().unwrap_or(child.start_byte())..child.end_byte();
        if chosen.is_some() {
            following = Some(range.start);
            break;
        }
        if range.end > at && doc.line_of(range.start) <= end_line {
            chosen = Some(range);
        } else {
            previous = Some(range);
        }
    }
    let mut range = chosen?;
    if around {
        let comma = |text: &str| text.trim_matches(|c: char| c.is_ascii_whitespace()) == ",";
        if let Some(next) = following.filter(|&next| comma(&text[range.end..next])) {
            range.end = next;
        } else {
            let tail = &text[range.end..list.end_byte() - 1];
            if comma(tail) {
                range.end += tail.find(',')? + 1;
            } else if let Some(prev) = previous
                .as_ref()
                .filter(|prev| comma(&text[prev.end..range.start]))
            {
                range.start = prev.end;
            } else if following.is_some() || previous.is_some() {
                // Do not discard a comment in order to reach a separator.
                return None;
            }
        }
    }
    checked_range(doc, range, false, deadline)
}

pub(crate) fn function_boundary(
    doc: &Document,
    at: usize,
    backward: bool,
    end: bool,
    count: usize,
) -> Result<usize, &'static str> {
    const TOO_SLOW: &str = "Rust syntax timed out";
    if doc
        .path()
        .and_then(std::path::Path::extension)
        .is_none_or(|extension| extension != "rs")
    {
        return Err("Rust source required");
    }
    if doc.len() > MAX_BYTES {
        return Err("Rust syntax size limit");
    }
    let deadline = Instant::now() + BUDGET;
    let text = doc.slice(0..doc.len());
    let tree = parse(&text, tree_sitter_rust::LANGUAGE.into(), deadline).ok_or(TOO_SLOW)?;
    let snapshot = doc.snapshot();
    let mut targets = Vec::new();
    let root = tree.root_node();
    let mut walk = root.walk();
    loop {
        if Instant::now() >= deadline {
            return Err(TOO_SLOW);
        }
        let node = walk.node();
        if node.kind() == "function_item" && !node.has_error() {
            let target = if end {
                doc.previous_grapheme(node.end_byte())
            } else {
                decorated_start(node, deadline)
                    .ok_or(TOO_SLOW)?
                    .start_byte()
            };
            if (backward && target < at || !backward && target > at)
                && snapshot.is_grapheme_boundary(target)
            {
                targets.push(target);
            }
        }
        if walk.goto_first_child() {
            continue;
        }
        while !walk.goto_next_sibling() {
            if !walk.goto_parent() {
                break;
            }
        }
        if walk.node() == root {
            break;
        }
    }
    targets.sort_unstable();
    targets.dedup();
    let index = if backward {
        targets.len().checked_sub(count)
    } else {
        count.checked_sub(1)
    };
    index
        .and_then(|index| targets.get(index))
        .copied()
        .ok_or("No Rust function boundary")
}

pub(crate) fn swap_ranges(
    doc: &Document,
    at: usize,
    function: bool,
    backward: bool,
) -> Option<(Range<usize>, Range<usize>)> {
    let deadline = Instant::now() + BUDGET;
    let text = source(doc)?;
    let tree = parse(&text, tree_sitter_rust::LANGUAGE.into(), deadline)?;
    let root = tree.root_node();
    let (current, other) = if function {
        let (node, start) = find(root, at, at, doc.line_of(at), deadline)?;
        if at < start || at >= node.end_byte() || node.has_error() {
            return None;
        }
        let current_start = swap_start(node, deadline)?;
        let mut peer = if backward {
            current_start.prev_named_sibling()?
        } else {
            node.next_named_sibling()?
        };
        // Attributes and doc comments preceding the next function are sibling nodes.
        while !backward && (peer.kind() == "attribute_item" || is_outer_doc(peer)) {
            if Instant::now() >= deadline {
                return None;
            }
            peer = peer.next_named_sibling()?;
        }
        if peer.kind() != "function_item" || peer.has_error() {
            return None;
        }
        (
            current_start.start_byte()..node.end_byte(),
            swap_start(peer, deadline)?.start_byte()..peer.end_byte(),
        )
    } else {
        let mut list = root.descendant_for_byte_range(at, at.checked_add(1)?)?;
        while !matches!(list.kind(), "parameters" | "arguments") {
            list = list.parent()?;
        }
        if list.has_error() {
            return None;
        }
        let mut cursor = list.walk();
        let mut attributes = None;
        let mut interleaved_comment = false;
        let mut parts = Vec::new();
        for item in list.children(&mut cursor) {
            if Instant::now() >= deadline {
                return None;
            }
            match item.kind() {
                "attribute_item" => {
                    attributes.get_or_insert(item.start_byte());
                    continue;
                }
                "line_comment" | "block_comment" => {
                    interleaved_comment |= attributes.is_some();
                    continue;
                }
                "_" => {}
                _ if !item.is_named() => continue,
                _ => {}
            }
            parts.push((
                attributes.take().unwrap_or(item.start_byte())..item.end_byte(),
                std::mem::take(&mut interleaved_comment)
                    || matches!(item.kind(), "self_parameter" | "variadic_parameter"),
            ));
        }
        let i = parts.iter().position(|(range, _)| range.contains(&at))?;
        let j = if backward { i.checked_sub(1)? } else { i + 1 };
        let (peer, fixed) = parts.get(j)?;
        if *fixed || parts[i].1 {
            return None;
        }
        (parts[i].0.clone(), peer.clone())
    };
    let gap = if backward {
        other.end..current.start
    } else {
        current.end..other.start
    };
    if gap.start > gap.end || text[gap].trim() != if function { "" } else { "," } {
        return None;
    }
    // The gap check protects the first item's trailing trivia. Check the
    // second item too: leaving a same-line comment there can reassign it.
    let last = current.end.max(other.end);
    let tail = text[last..doc.line_end(doc.line_of(last))].trim_start();
    let tail = if function {
        tail
    } else {
        tail.strip_prefix(',').unwrap_or(tail).trim_start()
    };
    if tail.starts_with("//") || tail.starts_with("/*") {
        return None;
    }
    let current = checked_range(doc, current, false, deadline)?.0;
    let other = checked_range(doc, other, false, deadline)?.0;
    Some((current, other))
}

fn swap_start(node: Node<'_>, deadline: Instant) -> Option<Node<'_>> {
    let decorated = decorated_start(node, deadline)?;
    let mut first = node;
    while first != decorated {
        if Instant::now() >= deadline {
            return None;
        }
        let prev = first.prev_named_sibling()?;
        if prev.kind() != "attribute_item" && !is_outer_doc(prev) {
            // Do not drag an ordinary comment, or detach metadata on its
            // other side, just because the item is moving away from the gap.
            return None;
        }
        first = prev;
    }
    Some(first)
}

fn is_outer_doc(node: Node<'_>) -> bool {
    matches!(node.kind(), "line_comment" | "block_comment")
        && node.child_by_field_name("outer").is_some()
}

fn find(
    root: Node<'_>,
    at: usize,
    end: usize,
    end_line: usize,
    deadline: Instant,
) -> Option<(Node<'_>, usize)> {
    let mut cursor = root.walk();
    let mut containing = None;
    let mut next = None;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let node = cursor.node();
        let visit = node.end_byte() > at && node.start_byte() <= end;
        // An attached attribute can start in range even if the `fn` starts just
        // beyond it. Check function siblings before pruning their descendants.
        if node.kind() == "function_item" && node.end_byte() > at {
            let start = decorated_start(node, deadline)?;
            if start.start_byte() <= at {
                containing = Some((node, start.start_byte()));
            } else if next.is_none() && start.start_position().row <= end_line {
                next = Some((node, start.start_byte()));
            }
        }
        if containing.is_some_and(|(node, _)| at < node.start_byte())
            || containing.is_none() && next.is_some()
        {
            break;
        }
        if visit && cursor.goto_first_child() {
            continue;
        }
        loop {
            if containing.is_some_and(|(node, _)| node == cursor.node()) {
                return containing;
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return containing.or(next);
            }
        }
    }
    containing.or(next)
}

fn decorated_start(node: Node<'_>, deadline: Instant) -> Option<Node<'_>> {
    let mut first = node;
    let mut sibling = node;
    while let Some(prev) = sibling.prev_named_sibling() {
        if Instant::now() >= deadline {
            return None;
        }
        let comment = matches!(prev.kind(), "line_comment" | "block_comment");
        if prev.kind() == "attribute_item" || comment && prev.child_by_field_name("outer").is_some()
        {
            first = prev;
        } else if !comment || prev.child_by_field_name("inner").is_some() {
            break;
        }
        sibling = prev;
    }
    Some(first)
}
