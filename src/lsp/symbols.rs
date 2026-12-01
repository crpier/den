//! Decode the current document's symbol list using its synced snapshot.
use super::{
    Client, Encoding, LookupKind, LookupTarget, MAX_TARGETS, Position, Source, file_uri, line_text,
    uri_path,
};
use crate::workspace::DocumentId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, io, ops::Range, path::Path, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    time::timeout,
};

const MAX_DEPTH: usize = 16;
const MAX_LABEL: usize = 512;
const MAX_OUTLINE_SYMBOLS: usize = 4096;

pub struct SymbolScope {
    pub name: String,
    pub kind: u8,
    pub(crate) bytes: Range<usize>,
    pub(crate) name_end: usize,
    pub(crate) children: Vec<SymbolScope>,
}

pub struct SymbolOutline {
    pub(crate) document: DocumentId,
    pub(crate) revision: u64,
    pub(crate) path: std::path::PathBuf,
    pub(crate) roots: Vec<SymbolScope>,
}

impl Client {
    pub fn can_outline(&self, path: &Path, revision: u64) -> bool {
        self.server.as_ref().is_some_and(|server| {
            !server.connection.closed()
                && server.owns(path)
                && server.lookups.contains(&LookupKind::Symbols)
                && server
                    .synced
                    .get(path)
                    .is_some_and(|doc| doc.revision == revision)
        })
    }

    pub fn outline_readiness(&self) -> Option<watch::Receiver<Option<bool>>> {
        Some(self.server.as_ref()?.connection.readiness().clone())
    }

    /// Only query an already synced snapshot. Deliberate lookups and completion can
    /// reclaim the connection once the request frame has been fully written.
    pub async fn symbol_outline(
        &mut self,
        document: DocumentId,
        source: Source,
        cancel: oneshot::Receiver<()>,
    ) -> Option<SymbolOutline> {
        if !self.can_outline(&source.path, source.revision) {
            return None;
        }
        let server = self.server.as_mut()?;
        let send = timeout(
            Duration::from_millis(250),
            server.connection.start_request(
                "textDocument/documentSymbol",
                json!({"textDocument": {"uri": file_uri(&source.path)}}),
            ),
        )
        .await;
        let Ok(Ok(id)) = send else {
            self.discard_server();
            return Some(SymbolOutline {
                document,
                revision: source.revision,
                path: source.path,
                roots: Vec::new(),
            });
        };
        let result = tokio::select! {
            biased;
            _ = cancel => None,
            reply = timeout(Duration::from_secs(2), server.connection.reply(id)) => Some(reply),
        };
        let roots = match result {
            Some(Ok(Ok(reply))) => outline(&source, server.encoding, &reply).unwrap_or_default(),
            Some(Ok(Err(_))) => Vec::new(),
            canceled_or_timed_out => {
                if !matches!(
                    timeout(
                        Duration::from_millis(250),
                        server
                            .connection
                            .notify("$/cancelRequest", json!({"id": id}))
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    self.discard_server();
                }
                let _ = canceled_or_timed_out?;
                Vec::new()
            }
        };
        Some(SymbolOutline {
            document,
            revision: source.revision,
            path: source.path,
            roots,
        })
    }
}

fn outline(source: &Source, encoding: Encoding, reply: &Value) -> Option<Vec<SymbolScope>> {
    fn visit(
        source: &Source,
        encoding: Encoding,
        items: &[Value],
        enclosing: &Range<usize>,
        depth: usize,
        remaining: &mut usize,
    ) -> Option<Vec<SymbolScope>> {
        if depth == MAX_DEPTH {
            return items.is_empty().then(Vec::new);
        }
        let mut scopes = Vec::new();
        let offset = |value: &Value| {
            let Position { line, character } = Position::deserialize(value).ok()?;
            let text = line_text(&source.text, line)?;
            let col = encoding.exact_byte_column(text, character)?;
            let start = if line < source.text.line_len() {
                source.text.byte_of_line(line)
            } else {
                source.text.byte_len()
            };
            Some(start + col)
        };
        let range = |item: &Value| Some(offset(&item["start"])?..offset(&item["end"])?);
        for item in items {
            *remaining = remaining.checked_sub(1)?;
            // Flat SymbolInformation cannot tell us what encloses the caret.
            let (Some(name), Some(bytes), Some(name_bytes)) = (
                checked_label(&item["name"]),
                range(&item["range"]),
                range(&item["selectionRange"]),
            ) else {
                continue;
            };
            if !item["location"].is_null()
                || bytes.start < enclosing.start
                || bytes.end > enclosing.end
                || bytes.start >= bytes.end
                || name_bytes.start < bytes.start
                || name_bytes.end > bytes.end
                || name_bytes.start > name_bytes.end
            {
                continue;
            }
            let children = match item["children"].as_array() {
                Some(items) => visit(source, encoding, items, &bytes, depth + 1, remaining)?,
                None => Vec::new(),
            };
            let kind = item["kind"]
                .as_u64()
                .and_then(|kind| u8::try_from(kind).ok())
                .unwrap_or(0);
            scopes.push(SymbolScope {
                name: name.into(),
                kind,
                bytes,
                name_end: name_bytes.end,
                children,
            });
        }
        Some(scopes)
    }
    if reply.is_null() {
        return Some(Vec::new());
    }
    let mut remaining = MAX_OUTLINE_SYMBOLS;
    visit(
        source,
        encoding,
        reply.as_array()?,
        &(0..source.text.byte_len()),
        0,
        &mut remaining,
    )
}

pub(super) fn resolve(
    source: &Source,
    encoding: Encoding,
    reply: Value,
) -> io::Result<Vec<LookupTarget>> {
    if reply.is_null() {
        return Ok(Vec::new());
    }
    let items = reply
        .as_array()
        .ok_or_else(|| invalid("invalid document symbols"))?;
    let mut decoder = Symbols {
        source,
        encoding,
        seen: HashSet::new(),
        remaining: MAX_TARGETS,
        results: Vec::new(),
    };
    decoder.visit(items, "", 0)?;
    Ok(decoder.results)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct Symbols<'a> {
    source: &'a Source,
    encoding: Encoding,
    seen: HashSet<(usize, usize, String)>,
    remaining: usize,
    results: Vec<LookupTarget>,
}

impl Symbols<'_> {
    fn visit(&mut self, items: &[Value], parent: &str, depth: usize) -> io::Result<()> {
        if depth == MAX_DEPTH && !items.is_empty() {
            return Err(invalid("document symbols are nested too deeply"));
        }
        for item in items {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or_else(|| invalid("too many document symbols"))?;
            let Some(name) = checked_label(&item["name"]) else {
                continue;
            };
            let position = if item["location"].is_null() {
                &item["selectionRange"]["start"]
            } else {
                let path = item["location"]["uri"].as_str().and_then(uri_path);
                if path.as_deref() != Some(&self.source.path) {
                    continue;
                }
                &item["location"]["range"]["start"]
            };
            let parent = checked_label(&item["containerName"]).unwrap_or(parent);
            let label = if parent.is_empty() || parent.len() + 2 + name.len() > MAX_LABEL {
                name.to_owned()
            } else {
                format!("{parent}::{name}")
            };
            let kind = item["kind"]
                .as_u64()
                .and_then(|kind| u8::try_from(kind).ok());
            self.add(&label, position, kind.unwrap_or(0), depth);
            if let Some(children) = item["children"].as_array() {
                self.visit(children, &label, depth + 1)?;
            }
        }
        Ok(())
    }

    fn add(&mut self, label: &str, position: &Value, kind: u8, depth: usize) {
        let Ok(Position { line, character }) = Position::deserialize(position) else {
            return;
        };
        let source = self.source;
        let Some(text) = line_text(&source.text, line) else {
            return;
        };
        let Some(column) = self.encoding.exact_byte_column(text, character) else {
            return;
        };
        if text.is_grapheme_boundary(column) && self.seen.insert((line, column, label.into())) {
            let mut target = LookupTarget::new(
                source.path.clone(),
                label.into(),
                &source.text,
                Some(source.revision),
                line,
                column,
            );
            target.symbol = Some((kind, depth));
            self.results.push(target);
        }
    }
}

fn checked_label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= MAX_LABEL && !s.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crop::Rope;
    use serde_json::json;

    #[test]
    fn outline_uses_enclosing_ranges_and_exact_utf16_offsets() {
        let source = Source {
            path: "/workspace/main.rs".into(),
            text: Rope::from("😀 parent\r\n    child\r\nend\r\n"),
            revision: 0,
            dirty: false,
        };
        let range = |line, from, to| json!({"start":{"line":line,"character":from},"end":{"line":line,"character":to}});
        let reply = json!([
            {"name":"parent","kind":2,"range":{"start":{"line":0,"character":2},"end":{"line":2,"character":0}},"selectionRange":range(0,3,9),"children":[
                {"name":"child","range":range(1,4,9),"selectionRange":range(1,4,9)},
                {"name":"outside parent","range":range(2,0,3),"selectionRange":range(2,0,3)}
            ]},
            {"name":"invalid midpoint","range":range(0,1,9),"selectionRange":range(0,3,9)},
            {"name":"flat","location":{"uri":"file:///workspace/main.rs","range":range(1,4,9)}}
        ]);
        let roots = outline(&source, Encoding::Utf16, &reply).unwrap();
        let [parent] = roots.as_slice() else {
            panic!("expected one valid root");
        };
        assert_eq!(parent.bytes, 4..source.text.byte_of_line(2));
        let [child] = parent.children.as_slice() else {
            panic!("expected one valid child");
        };
        assert_eq!(child.name, "child");
        assert_eq!(
            child.bytes,
            source.text.byte_of_line(1) + 4..source.text.byte_of_line(1) + 9
        );
    }

    #[test]
    fn symbols_keep_their_scope_and_only_navigate_valid_positions_in_this_document() {
        let source = Source {
            path: "/workspace/main.rs".into(),
            text: Rope::from("trait Render {\r\n    /*😀*/ fn draw();\r\n}\r\n"),
            revision: 9,
            dirty: true,
        };
        let range = |line, character| json!({ "start": { "line": line, "character": character } });
        let result = resolve(&source, Encoding::Utf16, json!([
            {"name":"Render", "selectionRange":range(0,6), "children":[
                {"name":"draw", "selectionRange":range(1,14)},
                {"name":"bad surrogate boundary", "selectionRange":range(1,7)}
            ]},
            {"name":"other file", "location":{"uri":"file:///workspace/elsewhere.rs", "range":range(0,0)}},
            {"name":"out of range", "selectionRange":range(1,200)},
            {"name":"flat", "containerName":"module", "location":{"uri":"file:///workspace/main.rs", "range":range(2,0)}}
        ])).unwrap();
        let labels: Vec<_> = result.iter().map(|target| target.label.as_str()).collect();
        assert_eq!(labels, ["Render", "Render::draw", "module::flat"]);
        let draw = &result[1];
        assert_eq!(draw.column, "    /*😀*/ fn ".len());
        assert_eq!(draw.revision, Some(9));
        assert!(draw.text().contains("fn draw"));
    }
}
