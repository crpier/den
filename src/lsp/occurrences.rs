//! Same-buffer Rust references. Syntax only vetoes ambiguous locations; it
//! never supplies a reference or infers identity from spelling.
use super::{Connection, Encoding, Position, Source};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    ops::Range,
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, time::timeout};
use tree_sitter::{Node, ParseOptions, ParseState, Parser};

pub(crate) const MAX_BYTES: usize = 512 * 1024;
const MAX_OCCURRENCES: usize = 4096;

pub(super) fn canceled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "symbol navigation canceled")
}

pub(super) async fn request(
    connection: &mut Connection,
    method: &str,
    params: Value,
    cancel: &mut oneshot::Receiver<()>,
    wait: Duration,
) -> io::Result<Value> {
    if cancel.try_recv().is_ok() {
        return Err(canceled());
    }
    let write_budget = Duration::from_millis(250);
    // Only the reply wait may be interrupted; writes must finish the frame.
    let id = timeout(write_budget, connection.start_request(method, params)).await??;
    let error = tokio::select! {
        biased;
        _ = cancel => canceled(),
        reply = timeout(wait, connection.reply(id)) => {
            match reply {
                Ok(result) => return result,
                Err(_) => invalid("symbol references timed out"),
            }
        }
    };
    timeout(
        write_budget,
        connection.notify("$/cancelRequest", json!({"id": id})),
    )
    .await??;
    Err(error)
}

#[derive(Deserialize)]
struct LspRange {
    start: Position,
    end: Position,
}

pub(super) fn ring(
    source: &Source,
    uri: &str,
    encoding: Encoding,
    cursor: usize,
    reply: Value,
) -> io::Result<Vec<Range<usize>>> {
    let entries = match &reply {
        Value::Null => return Ok(Vec::new()),
        Value::Array(entries) => entries,
        _ => return Err(invalid("invalid symbol references reply")),
    };
    let deadline = Instant::now() + Duration::from_millis(80);
    let mut ranges = Vec::new();
    for entry in entries {
        if Instant::now() >= deadline {
            return Err(invalid("symbol reference validation timed out"));
        }
        if entry["uri"]
            .as_str()
            .ok_or_else(|| invalid("reference has no URI"))?
            != uri
        {
            continue;
        }
        if ranges.len() >= MAX_OCCURRENCES {
            return Err(invalid("too many same-buffer references"));
        }
        let range = LspRange::deserialize(&entry["range"])
            .map_err(|_| invalid("invalid reference range"))?;
        ranges.push(
            exact_range(source, encoding, range)
                .ok_or_else(|| invalid("reference falls outside the live buffer"))?,
        );
    }
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    ranges.dedup();
    if ranges.len() < 2 || !ranges.iter().any(|range| range.contains(&cursor)) {
        return Ok(Vec::new());
    }
    if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err(invalid("overlapping symbol references"));
    }

    let text = source.text.to_string();
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .expect("compatible bundled Rust grammar");
    let mut expired = |_: &ParseState| Instant::now() >= deadline;
    let tree = parser
        .parse_with_options(
            &mut |offset, _| &text.as_bytes()[offset..],
            None,
            Some(ParseOptions::new().progress_callback(&mut expired)),
        )
        .ok_or_else(|| invalid("could not validate Rust reference ranges"))?;
    let root = tree.root_node();
    ranges.retain(|range| single_role_identifier(root, range));
    if ranges.len() < 2 || !ranges.iter().any(|range| range.contains(&cursor)) {
        ranges.clear();
    }
    Ok(ranges)
}

fn exact_range(source: &Source, encoding: Encoding, range: LspRange) -> Option<Range<usize>> {
    let line = range.start.line;
    if line != range.end.line || line >= source.text.line_len() {
        return None;
    }
    let content = source.text.line(line);
    let start = encoding.exact_byte_column(content, range.start.character)?;
    let end = encoding.exact_byte_column(content, range.end.character)?;
    if start >= end || !content.is_grapheme_boundary(start) || !content.is_grapheme_boundary(end) {
        return None;
    }
    let base = source.text.byte_of_line(line);
    Some(base + start..base + end)
}

fn single_role_identifier(root: Node<'_>, range: &Range<usize>) -> bool {
    let Some(node) = root.named_descendant_for_byte_range(range.start, range.end) else {
        return false;
    };
    if node.byte_range() != *range
        || !matches!(
            node.kind(),
            "identifier" | "field_identifier" | "type_identifier" | "self"
        )
    {
        return false;
    }
    // Shorthand crosses field and binding identities. Token trees may be
    // interpreted only after macro expansion, so they're not safe landings.
    let mut ancestor = node.parent();
    while let Some(node) = ancestor {
        if matches!(
            node.kind(),
            "shorthand_field_initializer" | "token_tree" | "token_tree_pattern" | "ERROR"
        ) {
            return false;
        }
        ancestor = node.parent();
    }
    true
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
